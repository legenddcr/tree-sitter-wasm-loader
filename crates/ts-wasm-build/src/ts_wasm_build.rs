use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use thiserror::Error;
use tree_sitter_wasm_loader::{validate_wasm_grammar, GrammarError, WasmGrammarInfo};

/// WASI SDK version whose clang flags have been verified with this crate.
pub const WASI_SDK_VERSION: &str = "34";

/// Maximum linear memory declared for a compiled grammar module.
///
/// An explicit maximum lets browser loaders make the memory shared by changing
/// only its flags, without altering the module's limits.
pub const WASM_MAX_MEMORY_BYTES: u64 = 4 * 1024 * 1024 * 1024;

/// Errors produced by the grammar build tool.
#[derive(Debug, Error)]
pub enum BuildError {
    #[error(
        "invalid grammar name `{name}`: expected snake_case matching [a-z_][a-z0-9_]* \
         because the entry point is exported as tree_sitter_<name>"
    )]
    InvalidGrammarName { name: String },

    #[error("grammar source directory `{path}` is missing parser.c")]
    MissingParser { path: PathBuf },

    #[error(
        "grammar source `{path}` uses `{scanner}`, but this builder only supports C scanners \
         (scanner.c). Convert the scanner to C or compile it with a custom build step"
    )]
    UnsupportedScanner { path: PathBuf, scanner: String },

    #[error(
        "could not find a WASI SDK clang. Searched: {searched:?}. \
             Run scripts/bootstrap-wasi-sdk.sh or set WASI_SDK_PATH"
    )]
    WasiSdkNotFound { searched: Vec<PathBuf> },

    #[error("WASI SDK `{sdk}` does not contain clang at `{clang}`")]
    ClangNotFound { sdk: PathBuf, clang: PathBuf },

    #[error("failed to run `{program}`: {source}")]
    SpawnCommand {
        program: String,
        #[source]
        source: std::io::Error,
    },

    #[error("`{program}` failed with status {status}: {stderr}")]
    CommandFailed {
        program: String,
        status: String,
        stderr: String,
    },

    #[error("failed to access `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("compiled wasm `{path}` failed validation: {source}")]
    Validation {
        path: PathBuf,
        #[source]
        source: GrammarError,
    },

    #[error("compiled grammar `{name}` was loaded as a native language, not wasm")]
    UnexpectedNativeLanguage { name: String },
}

/// Everything needed to compile one grammar to WebAssembly.
#[derive(Clone, Debug)]
pub struct BuildRequest {
    /// Snake-case grammar name; also the suffix of `tree_sitter_<name>`.
    pub grammar_name: String,
    /// Directory containing `parser.c` and optionally `scanner.c`.
    pub source_dir: PathBuf,
    /// Destination `.wasm` path.
    pub output_path: PathBuf,
    /// Path to a WASI SDK `clang` (not the host C compiler).
    pub clang_path: PathBuf,
    /// Rebuild even when the output is newer than all source files.
    pub force: bool,
    /// Validate the resulting module with the WASM tree-sitter runtime.
    pub validate: bool,
    /// Additional arguments appended to the clang invocation before input files.
    pub extra_flags: Vec<String>,
}

impl BuildRequest {
    pub fn new(
        grammar_name: impl Into<String>,
        source_dir: impl Into<PathBuf>,
        output_path: impl Into<PathBuf>,
        clang_path: impl Into<PathBuf>,
    ) -> Self {
        Self {
            grammar_name: grammar_name.into(),
            source_dir: source_dir.into(),
            output_path: output_path.into(),
            clang_path: clang_path.into(),
            force: false,
            validate: true,
            extra_flags: Vec::new(),
        }
    }

    pub fn force(mut self, force: bool) -> Self {
        self.force = force;
        self
    }

    pub fn validate(mut self, validate: bool) -> Self {
        self.validate = validate;
        self
    }

    pub fn extra_flags(mut self, flags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.extra_flags = flags.into_iter().map(Into::into).collect();
        self
    }
}

/// Result of a build request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildOutcome {
    Built {
        output_path: PathBuf,
        wasm_bytes: u64,
    },
    UpToDate {
        output_path: PathBuf,
    },
}

/// A resolved WASI SDK toolchain.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Toolchain {
    pub sdk_root: PathBuf,
    pub clang_path: PathBuf,
    pub version: String,
}

/// Compile one grammar to WebAssembly, optionally reusing an up-to-date output.
pub fn build_grammar(request: &BuildRequest) -> Result<BuildOutcome, BuildError> {
    validate_grammar_name(&request.grammar_name)?;

    let parser_path = request.source_dir.join("parser.c");
    if !parser_path.is_file() {
        return Err(BuildError::MissingParser {
            path: request.source_dir.clone(),
        });
    }

    let scanner_path = find_scanner(&request.source_dir)?;

    let mut dependencies = vec![parser_path.clone()];
    if let Some(scanner_path) = &scanner_path {
        dependencies.push(scanner_path.clone());
    }
    let parser_header = request.source_dir.join("tree_sitter").join("parser.h");
    if parser_header.is_file() {
        dependencies.push(parser_header);
    }

    if !request.force && output_is_up_to_date(&request.output_path, &dependencies)? {
        return Ok(BuildOutcome::UpToDate {
            output_path: request.output_path.clone(),
        });
    }

    let output_parent = request
        .output_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(output_parent).map_err(|source| BuildError::Io {
        path: output_parent.to_path_buf(),
        source,
    })?;

    let temp_file = tempfile::Builder::new()
        .prefix(".ts-wasm-")
        .suffix(".wasm")
        .tempfile_in(output_parent)
        .map_err(|source| BuildError::Io {
            path: output_parent.to_path_buf(),
            source,
        })?;
    let temp_path = temp_file.into_temp_path();

    let args = clang_args(request, &parser_path, scanner_path.as_deref(), &temp_path);
    let program = request.clang_path.display().to_string();
    let output = Command::new(&request.clang_path)
        .args(&args)
        .output()
        .map_err(|source| BuildError::SpawnCommand {
            program: program.clone(),
            source,
        })?;

    if !output.status.success() {
        return Err(BuildError::CommandFailed {
            program,
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }

    if request.validate {
        let bytes = fs::read(&temp_path).map_err(|source| BuildError::Io {
            path: temp_path.to_path_buf(),
            source,
        })?;
        let info = validate_wasm_grammar(&request.grammar_name, &bytes).map_err(|source| {
            BuildError::Validation {
                path: request.output_path.clone(),
                source,
            }
        })?;
        if !info.is_wasm {
            return Err(BuildError::UnexpectedNativeLanguage {
                name: request.grammar_name.clone(),
            });
        }
    }

    temp_path
        .persist(&request.output_path)
        .map_err(|error| BuildError::Io {
            path: request.output_path.clone(),
            source: error.error,
        })?;

    let wasm_bytes = fs::metadata(&request.output_path)
        .map_err(|source| BuildError::Io {
            path: request.output_path.clone(),
            source,
        })?
        .len();

    Ok(BuildOutcome::Built {
        output_path: request.output_path.clone(),
        wasm_bytes,
    })
}

/// Validate that `name` is snake_case as required by tree-sitter's WASM ABI.
pub fn validate_grammar_name(name: &str) -> Result<(), BuildError> {
    let mut chars = name.chars();
    let starts_valid = chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_');
    let rest_valid = chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_');
    if starts_valid && rest_valid {
        Ok(())
    } else {
        Err(BuildError::InvalidGrammarName {
            name: name.to_string(),
        })
    }
}

/// Read and load a compiled grammar module without building it.
pub fn validate_wasm_file(
    grammar_name: &str,
    wasm_path: &Path,
) -> Result<WasmGrammarInfo, BuildError> {
    validate_grammar_name(grammar_name)?;
    let bytes = fs::read(wasm_path).map_err(|source| BuildError::Io {
        path: wasm_path.to_path_buf(),
        source,
    })?;
    validate_wasm_grammar(grammar_name, &bytes).map_err(|source| BuildError::Validation {
        path: wasm_path.to_path_buf(),
        source,
    })
}

/// Path to clang inside a WASI SDK root.
pub fn clang_path_for_sdk(sdk_root: &Path) -> PathBuf {
    let executable = if cfg!(windows) { "clang.exe" } else { "clang" };
    sdk_root.join("bin").join(executable)
}

/// Candidate WASI SDK roots searched by [`find_wasi_sdk`].
pub fn wasi_sdk_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    for variable in ["WASI_SDK_PATH", "TREE_SITTER_WASI_SDK_PATH"] {
        if let Some(path) = env::var_os(variable).filter(|value| !value.is_empty()) {
            candidates.push(PathBuf::from(path));
        }
    }

    candidates.push(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join(".tools")
            .join("wasi-sdk"),
    );

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            candidates.push(ancestor.join(".tools").join("wasi-sdk"));
        }
    }

    if let Some(home) = env::var_os("HOME") {
        candidates.push(PathBuf::from(home).join(".cache").join("wasi-sdk"));
    }

    candidates
}

/// Find the first candidate WASI SDK root containing `bin/clang`.
pub fn find_wasi_sdk() -> Option<PathBuf> {
    wasi_sdk_candidates().into_iter().find_map(|sdk_root| {
        let clang = clang_path_for_sdk(&sdk_root);
        if clang.is_file() {
            Some(fs::canonicalize(&sdk_root).unwrap_or(sdk_root))
        } else {
            None
        }
    })
}

/// Resolve a WASI SDK toolchain from explicit flags or environment/cache lookup.
pub fn resolve_toolchain(
    explicit_sdk: Option<&Path>,
    explicit_clang: Option<&Path>,
) -> Result<Toolchain, BuildError> {
    let (sdk_root, clang_path) = if let Some(clang) = explicit_clang {
        if !clang.is_file() {
            return Err(BuildError::ClangNotFound {
                sdk: explicit_sdk
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("<explicit clang>")),
                clang: clang.to_path_buf(),
            });
        }
        let inferred_sdk = clang
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_default();
        (
            explicit_sdk.map(Path::to_path_buf).unwrap_or(inferred_sdk),
            clang.to_path_buf(),
        )
    } else if let Some(sdk) = explicit_sdk {
        let clang = clang_path_for_sdk(sdk);
        if !clang.is_file() {
            return Err(BuildError::ClangNotFound {
                sdk: sdk.to_path_buf(),
                clang,
            });
        }
        (sdk.to_path_buf(), clang)
    } else {
        let sdk = find_wasi_sdk().ok_or_else(|| BuildError::WasiSdkNotFound {
            searched: wasi_sdk_candidates(),
        })?;
        let clang = clang_path_for_sdk(&sdk);
        (sdk, clang)
    };

    let program = clang_path.display().to_string();
    let output = Command::new(&clang_path)
        .arg("--version")
        .output()
        .map_err(|source| BuildError::SpawnCommand {
            program: program.clone(),
            source,
        })?;
    if !output.status.success() {
        return Err(BuildError::CommandFailed {
            program,
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let version = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()
        .unwrap_or("unknown")
        .trim()
        .to_string();

    Ok(Toolchain {
        sdk_root,
        clang_path,
        version,
    })
}

fn find_scanner(source_dir: &Path) -> Result<Option<PathBuf>, BuildError> {
    let c_scanner = source_dir.join("scanner.c");
    if c_scanner.is_file() {
        return Ok(Some(c_scanner));
    }
    for unsupported in ["scanner.cc", "scanner.cpp"] {
        let path = source_dir.join(unsupported);
        if path.is_file() {
            return Err(BuildError::UnsupportedScanner {
                path,
                scanner: unsupported.to_string(),
            });
        }
    }
    Ok(None)
}

fn output_is_up_to_date(output_path: &Path, dependencies: &[PathBuf]) -> Result<bool, BuildError> {
    let Some(output_mtime) = modified_time(output_path)? else {
        return Ok(false);
    };
    for dependency in dependencies {
        let dependency_mtime = modified_time(dependency)?.ok_or_else(|| BuildError::Io {
            path: dependency.clone(),
            source: std::io::Error::new(
                ErrorKind::NotFound,
                format!("dependency {} disappeared", dependency.display()),
            ),
        })?;
        if dependency_mtime > output_mtime {
            return Ok(false);
        }
    }
    Ok(true)
}

fn modified_time(path: &Path) -> Result<Option<SystemTime>, BuildError> {
    match fs::metadata(path) {
        Ok(metadata) => metadata
            .modified()
            .map(Some)
            .map_err(|source| BuildError::Io {
                path: path.to_path_buf(),
                source,
            }),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(source) => Err(BuildError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

fn clang_args(
    request: &BuildRequest,
    parser_path: &Path,
    scanner_path: Option<&Path>,
    output_path: &Path,
) -> Vec<OsString> {
    let mut args = vec![
        OsString::from("-fPIC"),
        OsString::from("-shared"),
        OsString::from("-Os"),
        OsString::from(format!("-Wl,--export=tree_sitter_{}", request.grammar_name)),
        OsString::from(format!("-Wl,--max-memory={WASM_MAX_MEMORY_BYTES}")),
        OsString::from("-o"),
        output_path.as_os_str().to_os_string(),
        OsString::from("-I"),
        request.source_dir.as_os_str().to_os_string(),
    ];
    args.extend(request.extra_flags.iter().map(OsString::from));
    args.push(parser_path.as_os_str().to_os_string());
    if let Some(scanner_path) = scanner_path {
        args.push(scanner_path.as_os_str().to_os_string());
    }
    args
}
