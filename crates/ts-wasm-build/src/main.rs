use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use ts_wasm_build::{
    build_grammar, resolve_toolchain, validate_grammar_name, validate_wasm_file, BuildOutcome,
    BuildRequest,
};

#[derive(Debug, Parser)]
#[command(
    name = "ts-wasm-build",
    version,
    about = "Compile and validate Tree-sitter grammars as WebAssembly modules"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Compile parser.c (and optional scanner.c) to a .wasm grammar
    Build {
        /// Snake-case grammar name; must match the exported tree_sitter_<name> symbol
        #[arg(long)]
        name: String,
        /// Directory containing parser.c and optional scanner.c
        #[arg(long)]
        source: PathBuf,
        /// Destination .wasm path
        #[arg(long)]
        output: PathBuf,
        /// WASI SDK root (defaults to WASI_SDK_PATH or .tools/wasi-sdk)
        #[arg(long)]
        wasi_sdk: Option<PathBuf>,
        /// Explicit path to a WASI SDK clang
        #[arg(long)]
        clang: Option<PathBuf>,
        /// Rebuild even if the output is up to date
        #[arg(long)]
        force: bool,
        /// Skip loading the built module with the runtime validator
        #[arg(long)]
        no_validate: bool,
        /// Extra argument passed to clang (repeatable)
        #[arg(long = "flag")]
        flags: Vec<String>,
    },
    /// Load a .wasm grammar with the tree-sitter WASM runtime and print metadata
    Validate {
        #[arg(long)]
        name: String,
        #[arg(long)]
        wasm: PathBuf,
    },
    /// Show the resolved WASI SDK and clang version
    Doctor {
        #[arg(long)]
        wasi_sdk: Option<PathBuf>,
        #[arg(long)]
        clang: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Command::Build {
            name,
            source,
            output,
            wasi_sdk,
            clang,
            force,
            no_validate,
            flags,
        } => {
            validate_grammar_name(&name)?;
            let clang_path = if let Some(clang) = clang {
                clang
            } else {
                resolve_toolchain(wasi_sdk.as_deref(), None)?.clang_path
            };
            let request = BuildRequest::new(name, source, output, clang_path)
                .force(force)
                .validate(!no_validate)
                .extra_flags(flags);
            match build_grammar(&request)? {
                BuildOutcome::Built {
                    output_path,
                    wasm_bytes,
                } => {
                    println!("built {} ({} bytes)", output_path.display(), wasm_bytes);
                }
                BuildOutcome::UpToDate { output_path } => {
                    println!("up to date: {}", output_path.display());
                }
            }
        }
        Command::Validate { name, wasm } => {
            let info = validate_wasm_file(&name, &wasm)?;
            println!("requested_name: {}", info.requested_name);
            println!(
                "reported_name: {}",
                info.reported_name.as_deref().unwrap_or("<none>")
            );
            println!("is_wasm: {}", info.is_wasm);
            println!("abi_version: {}", info.abi_version);
            println!("node_kind_count: {}", info.node_kind_count);
        }
        Command::Doctor { wasi_sdk, clang } => {
            let toolchain = resolve_toolchain(wasi_sdk.as_deref(), clang.as_deref())?;
            println!("sdk_root: {}", toolchain.sdk_root.display());
            println!("clang: {}", toolchain.clang_path.display());
            println!("version: {}", toolchain.version);
        }
    }
    Ok(())
}
