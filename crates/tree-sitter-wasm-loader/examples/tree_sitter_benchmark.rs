//! Microbenchmark comparing native and WASM Tree-sitter grammars.
//!
//! Run with:
//!   cargo run --release -p tree-sitter-wasm-loader --example tree_sitter_benchmark
//!
//! Optional arguments:
//!   --mode native|wasm|all   Default: all
//!   --size-kib <KiB>         Approximate source size per language. Default: 1024
//!   --iterations <count>     Default: 20

use std::error::Error;
use std::hint::black_box;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use tree_sitter_wasm_loader::{
    GrammarRegistry, InputEdit, Language, Parser, Point, Query, QueryCursor, StreamingIterator,
    Tree,
};

fn benchmark_error(message: impl Into<String>) -> Box<dyn Error> {
    Box::new(std::io::Error::other(message.into()))
}

enum Mode {
    Native,
    Wasm,
    All,
}

struct Config {
    mode: Mode,
    size_bytes: usize,
    iterations: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            mode: Mode::All,
            size_bytes: 1024 * 1024,
            iterations: 20,
        }
    }
}

fn parse_args() -> Result<Config, Box<dyn Error>> {
    let mut config = Config::default();
    let mut arguments = std::env::args().skip(1);

    while let Some(argument) = arguments.next() {
        match argument.as_str() {
            "--mode" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| benchmark_error("missing value for --mode"))?;
                config.mode = match value.as_str() {
                    "native" => Mode::Native,
                    "wasm" => Mode::Wasm,
                    "all" => Mode::All,
                    other => {
                        return Err(benchmark_error(format!(
                            "invalid mode {other:?}; expected native, wasm, or all"
                        )));
                    }
                };
            }
            "--size-kib" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| benchmark_error("missing value for --size-kib"))?;
                let kib = value
                    .parse::<usize>()
                    .map_err(|error| benchmark_error(format!("invalid --size-kib: {error}")))?;
                config.size_bytes = kib
                    .checked_mul(1024)
                    .ok_or_else(|| benchmark_error("--size-kib is too large"))?;
            }
            "--iterations" => {
                let value = arguments
                    .next()
                    .ok_or_else(|| benchmark_error("missing value for --iterations"))?;
                let iterations = value
                    .parse::<usize>()
                    .map_err(|error| benchmark_error(format!("invalid --iterations: {error}")))?;
                if iterations == 0 {
                    return Err(benchmark_error("--iterations must be greater than zero"));
                }
                config.iterations = iterations;
            }
            "--help" | "-h" => {
                println!(
                    "Usage: tree_sitter_benchmark [--mode native|wasm|all] [--size-kib N] [--iterations N]"
                );
                std::process::exit(0);
            }
            other => {
                return Err(benchmark_error(format!("unknown argument: {other}")));
            }
        }
    }

    Ok(config)
}

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn generate_json(target_bytes: usize) -> String {
    let mut source = String::with_capacity(target_bytes + 1024);
    source.push('[');
    let item = r#"{"id": 12345, "name": "benchmark item", "active": true, "values": [1, 2, 3, null], "nested": {"key": "value", "count": 42}}"#;
    let mut first = true;
    while source.len() + item.len() < target_bytes {
        if !first {
            source.push(',');
        }
        first = false;
        source.push_str(item);
    }
    source.push(']');
    source
}

fn generate_toml(target_bytes: usize) -> String {
    let mut source = String::with_capacity(target_bytes + 1024);
    let mut index = 0usize;
    while source.len() < target_bytes {
        source.push_str(&format!(
            "[table_{index}]\nname = \"benchmark item {index}\"\nactive = true\ncount = {index}\nvalues = [1, 2, 3]\n\n"
        ));
        index += 1;
    }
    source
}

fn insertion_offset(source: &str) -> usize {
    let midpoint = source.len() / 2;
    source[midpoint..]
        .find(' ')
        .map_or(midpoint, |offset| midpoint + offset + 1)
}

fn point_at(source: &str, offset: usize) -> Point {
    let prefix = &source[..offset];
    let row = prefix.bytes().filter(|byte| *byte == b'\n').count();
    let column = prefix
        .rsplit_once('\n')
        .map_or(prefix.len(), |(_, after)| after.len());
    Point::new(row, column)
}

fn insert_space(source: &mut String, offset: usize, tree: &mut Tree) {
    let start_position = point_at(source, offset);
    source.insert(offset, ' ');
    let new_end_position = Point::new(start_position.row, start_position.column + 1);
    tree.edit(&InputEdit {
        start_byte: offset,
        old_end_byte: offset,
        new_end_byte: offset + 1,
        start_position,
        old_end_position: start_position,
        new_end_position,
    });
}

fn print_rss(label: &str) {
    match rss_kib() {
        Some(kib) => println!("{label}: {kib} KiB RSS"),
        None => println!("{label}: RSS unavailable"),
    }
}

fn rss_kib() -> Option<u64> {
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                return rest.split_whitespace().next()?.parse().ok();
            }
        }
    }

    let output = std::process::Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()?.trim().parse().ok()
}

fn print_parse_result(
    label: &str,
    source_bytes: usize,
    iterations: usize,
    total: Duration,
    best: Duration,
    nodes: usize,
) {
    let average = total / iterations as u32;
    let average_ms = average.as_secs_f64() * 1000.0;
    let mebibytes = source_bytes as f64 / (1024.0 * 1024.0);
    let throughput = if average.as_secs_f64() > 0.0 {
        mebibytes / average.as_secs_f64()
    } else {
        0.0
    };
    println!(
        "{label}: {:.2} MiB, nodes={nodes}, avg={:.2} ms ({:.1} MiB/s), best={:.2} ms",
        mebibytes,
        average_ms,
        throughput,
        best.as_secs_f64() * 1000.0
    );
}

fn benchmark_parse_native(
    label: &str,
    language: &Language,
    source: &str,
    iterations: usize,
) -> Result<(), Box<dyn Error>> {
    let mut parser = Parser::new();
    parser.set_language(language)?;
    let initial_tree = parser
        .parse(source, None)
        .ok_or_else(|| benchmark_error("parser returned no tree"))?;
    let nodes = initial_tree.root_node().descendant_count();

    let mut total = Duration::ZERO;
    let mut best = Duration::MAX;
    for _ in 0..iterations {
        let start = Instant::now();
        let tree = parser
            .parse(black_box(source), None)
            .ok_or_else(|| benchmark_error("parser returned no tree"))?;
        let elapsed = start.elapsed();
        black_box(&tree);
        total += elapsed;
        best = best.min(elapsed);
    }

    print_parse_result(label, source.len(), iterations, total, best, nodes);
    Ok(())
}

fn benchmark_parse_wasm(
    label: &str,
    registry: &GrammarRegistry,
    language: &Language,
    source: &str,
    iterations: usize,
) -> Result<(), Box<dyn Error>> {
    let initial_tree = registry.parse(language, source, None)?;
    let nodes = initial_tree.root_node().descendant_count();

    let mut total = Duration::ZERO;
    let mut best = Duration::MAX;
    for _ in 0..iterations {
        let start = Instant::now();
        let tree = registry.parse(language, black_box(source), None)?;
        let elapsed = start.elapsed();
        black_box(&tree);
        total += elapsed;
        best = best.min(elapsed);
    }

    print_parse_result(label, source.len(), iterations, total, best, nodes);
    Ok(())
}

fn benchmark_incremental_native(
    label: &str,
    language: &Language,
    source: &str,
    iterations: usize,
) -> Result<(), Box<dyn Error>> {
    let mut parser = Parser::new();
    parser.set_language(language)?;
    let mut edited_source = source.to_owned();
    let offset = insertion_offset(&edited_source);
    let mut tree = parser
        .parse(&edited_source, None)
        .ok_or_else(|| benchmark_error("parser returned no tree"))?;

    let mut total = Duration::ZERO;
    let mut best = Duration::MAX;
    for _ in 0..iterations {
        insert_space(&mut edited_source, offset, &mut tree);
        let start = Instant::now();
        tree = parser
            .parse(black_box(&edited_source), Some(&tree))
            .ok_or_else(|| benchmark_error("parser returned no tree"))?;
        let elapsed = start.elapsed();
        total += elapsed;
        best = best.min(elapsed);
    }
    black_box(&tree);

    let average = total / iterations as u32;
    println!(
        "{label}: avg={:.2} ms, best={:.2} ms",
        average.as_secs_f64() * 1000.0,
        best.as_secs_f64() * 1000.0
    );
    Ok(())
}

fn benchmark_incremental_wasm(
    label: &str,
    registry: &GrammarRegistry,
    language: &Language,
    source: &str,
    iterations: usize,
) -> Result<(), Box<dyn Error>> {
    let mut edited_source = source.to_owned();
    let offset = insertion_offset(&edited_source);
    let mut tree = registry.parse(language, &edited_source, None)?;

    let mut total = Duration::ZERO;
    let mut best = Duration::MAX;
    for _ in 0..iterations {
        insert_space(&mut edited_source, offset, &mut tree);
        let start = Instant::now();
        tree = registry.parse(language, black_box(&edited_source), Some(&tree))?;
        let elapsed = start.elapsed();
        total += elapsed;
        best = best.min(elapsed);
    }
    black_box(&tree);

    let average = total / iterations as u32;
    println!(
        "{label}: avg={:.2} ms, best={:.2} ms",
        average.as_secs_f64() * 1000.0,
        best.as_secs_f64() * 1000.0
    );
    Ok(())
}

fn benchmark_query(
    label: &str,
    language: &Language,
    tree: &Tree,
    source: &str,
    query_source: &str,
    iterations: usize,
) -> Result<(), Box<dyn Error>> {
    let query = Query::new(language, query_source)?;
    let mut total = Duration::ZERO;
    let mut best = Duration::MAX;
    let mut captures = 0usize;

    for _ in 0..iterations {
        let start = Instant::now();
        let mut cursor = QueryCursor::new();
        let mut matches = cursor.matches(&query, tree.root_node(), source.as_bytes());
        let mut count = 0usize;
        while let Some(query_match) = matches.next() {
            count += query_match.captures().len();
        }
        let elapsed = start.elapsed();
        black_box(count);
        captures = count;
        total += elapsed;
        best = best.min(elapsed);
    }

    let average = total / iterations as u32;
    println!(
        "{label}: avg={:.2} ms, best={:.2} ms, captures={captures}",
        average.as_secs_f64() * 1000.0,
        best.as_secs_f64() * 1000.0
    );
    Ok(())
}

fn run_native(
    config: &Config,
    json_source: &str,
    toml_source: &str,
    query_source: &str,
) -> Result<(), Box<dyn Error>> {
    let json_language: Language = tree_sitter_json::LANGUAGE.into();
    let toml_language: Language = tree_sitter_toml_ng::LANGUAGE.into();

    println!("== native grammars ==");
    print_rss("rss baseline");
    benchmark_parse_native(
        "native json full parse",
        &json_language,
        json_source,
        config.iterations,
    )?;
    benchmark_parse_native(
        "native toml full parse",
        &toml_language,
        toml_source,
        config.iterations,
    )?;
    benchmark_incremental_native(
        "native json incremental parse",
        &json_language,
        json_source,
        config.iterations,
    )?;
    benchmark_incremental_native(
        "native toml incremental parse",
        &toml_language,
        toml_source,
        config.iterations,
    )?;

    let mut parser = Parser::new();
    parser.set_language(&json_language)?;
    let tree = parser
        .parse(json_source, None)
        .ok_or_else(|| benchmark_error("parser returned no tree"))?;
    benchmark_query(
        "native json query",
        &json_language,
        &tree,
        json_source,
        query_source,
        config.iterations,
    )?;
    drop(tree);
    print_rss("rss after native benchmark");
    Ok(())
}

fn run_wasm(
    config: &Config,
    workspace: &Path,
    json_source: &str,
    toml_source: &str,
    query_source: &str,
) -> Result<(), Box<dyn Error>> {
    let wasm_directory = workspace.join("fixtures").join("wasm");
    let registry = GrammarRegistry::new()?;
    if !registry.register_wasm_path("json", wasm_directory.join("json.wasm")) {
        return Err(benchmark_error("failed to register json wasm fixture"));
    }
    if !registry.register_wasm_path("toml", wasm_directory.join("toml.wasm")) {
        return Err(benchmark_error("failed to register toml wasm fixture"));
    }

    println!("== wasm grammars ==");
    print_rss("rss baseline");
    let json_load_start = Instant::now();
    let json_language = futures::executor::block_on(registry.load("json"))?;
    let json_load_time = json_load_start.elapsed();
    let toml_load_start = Instant::now();
    let toml_language = futures::executor::block_on(registry.load("toml"))?;
    let toml_load_time = toml_load_start.elapsed();
    println!(
        "wasm load: json={:.2} ms, toml={:.2} ms",
        json_load_time.as_secs_f64() * 1000.0,
        toml_load_time.as_secs_f64() * 1000.0
    );
    print_rss("rss after wasm load");

    benchmark_parse_wasm(
        "wasm json full parse",
        &registry,
        &json_language,
        json_source,
        config.iterations,
    )?;
    benchmark_parse_wasm(
        "wasm toml full parse",
        &registry,
        &toml_language,
        toml_source,
        config.iterations,
    )?;
    benchmark_incremental_wasm(
        "wasm json incremental parse",
        &registry,
        &json_language,
        json_source,
        config.iterations,
    )?;
    benchmark_incremental_wasm(
        "wasm toml incremental parse",
        &registry,
        &toml_language,
        toml_source,
        config.iterations,
    )?;

    let tree = registry.parse(&json_language, json_source, None)?;
    benchmark_query(
        "wasm json query",
        &json_language,
        &tree,
        json_source,
        query_source,
        config.iterations,
    )?;
    drop(tree);
    print_rss("rss after wasm benchmark");
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let config = parse_args()?;
    let workspace = workspace_root();
    let json_source = generate_json(config.size_bytes);
    let toml_source = generate_toml(config.size_bytes);
    let query_source = std::fs::read_to_string(
        workspace
            .join("fixtures")
            .join("queries")
            .join("json")
            .join("highlights.scm"),
    )?;

    println!(
        "Tree-sitter native vs WASM microbenchmark (json {} bytes, toml {} bytes, iterations={})",
        json_source.len(),
        toml_source.len(),
        config.iterations
    );

    match config.mode {
        Mode::Native => {
            run_native(&config, &json_source, &toml_source, &query_source)?;
        }
        Mode::Wasm => {
            run_wasm(
                &config,
                &workspace,
                &json_source,
                &toml_source,
                &query_source,
            )?;
        }
        Mode::All => {
            run_native(&config, &json_source, &toml_source, &query_source)?;
            println!();
            run_wasm(
                &config,
                &workspace,
                &json_source,
                &toml_source,
                &query_source,
            )?;
        }
    }

    Ok(())
}
