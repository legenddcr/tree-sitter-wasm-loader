use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use futures::executor::block_on;
use tree_sitter_wasm_loader::{validate_wasm_grammar, GrammarRegistry};
use ts_wasm_build::{
    build_grammar, resolve_toolchain, validate_grammar_name, validate_wasm_file, BuildError,
    BuildOutcome, BuildRequest, Toolchain,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn fixture_src(grammar: &str) -> PathBuf {
    workspace_root()
        .join("fixtures")
        .join("grammars")
        .join(grammar)
        .join("src")
}

fn copy_dir_all(source: &Path, destination: &Path) -> TestResult {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let destination_path = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &destination_path)?;
        } else {
            fs::copy(entry.path(), destination_path)?;
        }
    }
    Ok(())
}

fn toolchain_or_skip() -> TestResult<Option<Toolchain>> {
    match resolve_toolchain(None, None) {
        Ok(toolchain) => Ok(Some(toolchain)),
        Err(BuildError::WasiSdkNotFound { .. })
            if std::env::var_os("REQUIRE_WASI_SDK").is_none() =>
        {
            eprintln!(
                "skipping WASI SDK integration test: run scripts/bootstrap-wasi-sdk.sh \
                 or set REQUIRE_WASI_SDK=1 to make this failure fatal"
            );
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

#[test]
fn validates_grammar_names() -> TestResult {
    validate_grammar_name("json")?;
    validate_grammar_name("embedded_template2")?;
    assert!(matches!(
        validate_grammar_name("Json"),
        Err(BuildError::InvalidGrammarName { .. })
    ));
    assert!(matches!(
        validate_grammar_name("tree-sitter"),
        Err(BuildError::InvalidGrammarName { .. })
    ));
    assert!(matches!(
        validate_grammar_name(""),
        Err(BuildError::InvalidGrammarName { .. })
    ));
    Ok(())
}

#[test]
fn rejects_cpp_scanners_with_actionable_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("parser.c"), b"")?;
    fs::write(dir.path().join("scanner.cc"), b"")?;
    let request = BuildRequest::new(
        "json",
        dir.path(),
        dir.path().join("json.wasm"),
        dir.path().join("clang"),
    );
    let error = build_grammar(&request).expect_err("scanner.cc must be rejected");
    assert!(matches!(error, BuildError::UnsupportedScanner { .. }));
    Ok(())
}

#[test]
fn reports_missing_parser_with_actionable_error() -> TestResult {
    let dir = tempfile::tempdir()?;
    let request = BuildRequest::new(
        "json",
        dir.path(),
        dir.path().join("json.wasm"),
        dir.path().join("clang"),
    );
    let error = build_grammar(&request).expect_err("missing parser.c must fail");
    assert!(matches!(error, BuildError::MissingParser { .. }));
    Ok(())
}

#[test]
fn builds_json_and_toml_from_source() -> TestResult {
    let Some(toolchain) = toolchain_or_skip()? else {
        return Ok(());
    };

    let temp = tempfile::tempdir()?;
    let json_source = temp.path().join("src/json");
    let toml_source = temp.path().join("src/toml");
    copy_dir_all(&fixture_src("json"), &json_source)?;
    copy_dir_all(&fixture_src("toml"), &toml_source)?;

    let json_output = temp.path().join("grammars/json.wasm");
    let json_request =
        BuildRequest::new("json", &json_source, &json_output, &toolchain.clang_path).force(true);
    let outcome = build_grammar(&json_request)?;
    match outcome {
        BuildOutcome::Built {
            output_path,
            wasm_bytes,
        } => {
            assert_eq!(output_path, json_output);
            assert!(wasm_bytes > 0);
        }
        BuildOutcome::UpToDate { .. } => return Err("expected a fresh build".into()),
    }

    let json_info = validate_wasm_file("json", &json_output)?;
    assert!(json_info.is_wasm);
    assert_eq!(json_info.requested_name, "json");
    assert!(json_info.abi_version > 0);
    assert!(json_info.node_kind_count > 10);

    // A second build without force reuses the output.
    let cached_request = json_request.force(false);
    assert!(matches!(
        build_grammar(&cached_request)?,
        BuildOutcome::UpToDate { .. }
    ));

    // A source file newer than the output triggers a rebuild.
    std::thread::sleep(Duration::from_millis(20));
    let parser_path = json_source.join("parser.c");
    let mut parser_content = fs::read(&parser_path)?;
    parser_content.push(b'\n');
    fs::write(&parser_path, &parser_content)?;
    assert!(matches!(
        build_grammar(&cached_request)?,
        BuildOutcome::Built { .. }
    ));

    // `force` rebuilds even when the output is already up to date.
    assert!(matches!(
        build_grammar(&cached_request.force(true))?,
        BuildOutcome::Built { .. }
    ));

    let toml_output = temp.path().join("grammars/toml.wasm");
    let toml_request =
        BuildRequest::new("toml", &toml_source, &toml_output, &toolchain.clang_path).force(true);
    let outcome = build_grammar(&toml_request)?;
    assert!(matches!(outcome, BuildOutcome::Built { .. }));
    let toml_info = validate_wasm_file("toml", &toml_output)?;
    assert!(toml_info.is_wasm);
    assert_eq!(toml_info.requested_name, "toml");

    let registry = GrammarRegistry::new()?;
    assert!(registry.register_wasm_path("json", &json_output));
    assert!(registry.register_wasm_path("toml", &toml_output));
    let json_language = block_on(registry.load("json"))?;
    let json_tree = registry.parse(&json_language, r#"{"built": true}"#, None)?;
    assert!(!json_tree.root_node().has_error());

    let toml_language = block_on(registry.load("toml"))?;
    let toml_tree = registry.parse(&toml_language, "built = true\n", None)?;
    assert!(!toml_tree.root_node().has_error());
    Ok(())
}

#[test]
fn prebuilt_fixtures_validate() -> TestResult {
    let root = workspace_root();
    let json_bytes = fs::read(root.join("fixtures/wasm/json.wasm"))?;
    let info = validate_wasm_grammar("json", &json_bytes)?;
    assert!(info.is_wasm);
    assert_eq!(info.requested_name, "json");

    let toml_bytes = fs::read(root.join("fixtures/wasm/toml.wasm"))?;
    let info = validate_wasm_grammar("toml", &toml_bytes)?;
    assert!(info.is_wasm);
    assert_eq!(info.requested_name, "toml");
    Ok(())
}
