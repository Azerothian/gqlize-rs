//! The `gqlize` command line (`build`, `print`, `check`, `rls:sql`), with
//! gqlize's flags, messages and exit codes (0 ok, 1 drift or failure, 2
//! usage error).
//!
//! gqlize loads its models from a config file at run time; a Rust app's
//! models are compiled in, so the app supplies them in a small binary of
//! its own:
//!
//! ```no_run
//! # use gqlize::cli::{CliConfig, Profile};
//! # fn models() -> gqlize::Models { gqlize::Models::new() }
//! fn main() {
//!     let registry = models().registry().expect("models");
//!     gqlize::cli::main(CliConfig::new(registry).profile(Profile::default()));
//! }
//! ```

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ormize::model::Registry;

use crate::schema::SchemaOptions;
use crate::snapshot::{self, BuildArtifactOptions, FingerprintOptions};

/// One schema the app builds (gqlize's config `profiles`, or its top level
/// for the unnamed default). Everything but `options` can also come from a
/// `gqlize.config.json` ([`ConfigFile`]), which wins over these.
#[derive(Clone, Default)]
pub struct Profile {
    /// `None`: the default profile (the config's top level).
    pub name: Option<String>,
    pub options: SchemaOptions,
    /// Artifact path (default `./gqlize.schema.json`; a named profile's is
    /// the default's with its name before the extension).
    pub out: Option<PathBuf>,
    /// Also write the SDL here.
    pub sdl: Option<PathBuf>,
    pub pretty: Option<bool>,
    /// Recorded in the fingerprint (default: the profile's name).
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
}

impl Profile {
    pub fn named(name: impl Into<String>, options: SchemaOptions) -> Self {
        Profile {
            name: Some(name.into()),
            options,
            ..Default::default()
        }
    }
}

/// The data half of gqlize's config file, as JSON (`gqlize.config.json`):
/// gqlize's `GqlizeConfig` without `orm` and `options`, which are code (the
/// app's [`CliConfig`]).
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFile {
    #[serde(flatten)]
    pub root: ProfileFile,
    #[serde(default)]
    pub profiles: indexmap::IndexMap<String, ProfileFile>,
}

/// One profile's data in a [`ConfigFile`].
#[derive(Debug, Clone, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileFile {
    pub out: Option<String>,
    pub sdl: Option<String>,
    pub pretty: Option<bool>,
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
}

/// The config file's names, in the order they are looked for.
pub const CONFIG_NAMES: [&str; 1] = ["gqlize.config.json"];

/// A profile ready to run.
#[derive(Clone)]
pub struct ResolvedProfile {
    pub name: Option<String>,
    pub options: SchemaOptions,
    pub out: PathBuf,
    pub sdl: Option<PathBuf>,
    pub pretty: bool,
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
}

impl ResolvedProfile {
    fn profiles(&self) -> FingerprintOptions {
        FingerprintOptions {
            permission_profile: self.permission_profile.clone(),
            id_profile: self.id_profile.clone(),
            cursor_profile: self.cursor_profile.clone(),
        }
    }
}

/// What the command line works on: the app's models and its profiles (the
/// first unnamed one is the default).
#[derive(Clone)]
pub struct CliConfig {
    pub registry: Arc<Registry>,
    pub profiles: Vec<Profile>,
    /// `rls:sql`: also create the roles policies name.
    pub manage_roles: bool,
}

impl CliConfig {
    pub fn new(registry: Registry) -> Self {
        CliConfig {
            registry: Arc::new(registry),
            profiles: Vec::new(),
            manage_roles: false,
        }
    }

    pub fn profile(mut self, p: Profile) -> Self {
        self.profiles.push(p);
        self
    }
}

pub const HELP: &str = "gqlize — pre-generate and verify GraphQL schema artifacts

Usage
  gqlize build [options]     build the schema artifact(s)
  gqlize print [options]     print the schema as SDL
  gqlize check [options]     compare an artifact against the live definitions
  gqlize rls:sql [options]   print idempotent RLS DDL from definitions (no DB)

Common
  -p, --profile <name>       build one named profile
      --all-profiles         build every named profile
      --permission-profile <id>
                             opaque id recorded in the fingerprint; override the
                             config's value
  -h, --help                 show this help
  -v, --version              print the gqlize version

build
  -o, --out <path>           artifact path (default: ./gqlize.schema.json)
      --sdl <path>           also write an SDL sidecar
      --pretty               indent the artifact JSON (default: compact)
      --gzip                 gzip the artifact (appends .gz if absent)

print
      --from-artifact <path> print from an artifact instead of a live build
      --sorted               lexicographically sort the schema first

check
      --artifact <path>      artifact to check (default: the resolved out path)
      --no-strict            compare fingerprints only; skip the live SDL diff

Exit codes
  0  ok      1  drift or failure      2  usage error
";

/// The parsed arguments.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    pub command: String,
    /// `-c, --config`: the config file.
    pub config: Option<String>,
    pub help: bool,
    pub version: bool,
    pub out: Option<String>,
    pub sdl: Option<String>,
    pub profile: Option<String>,
    pub all_profiles: bool,
    pub permission_profile: Option<String>,
    pub pretty: Option<bool>,
    pub gzip: bool,
    pub from_artifact: Option<String>,
    pub artifact: Option<String>,
    pub sorted: bool,
    pub strict: bool,
}

const COMMANDS: [&str; 4] = ["build", "print", "check", "rls:sql"];

/// gqlize `parseCliArgs`.
pub fn parse_args(argv: &[String]) -> Result<Args, String> {
    let mut a = Args {
        strict: true,
        help: argv.is_empty(),
        ..Default::default()
    };
    let mut positionals = Vec::new();
    let mut it = argv.iter().filter(|x| x.as_str() != "--");
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut value = |name: &str| -> Result<String, String> {
            inline
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or_else(|| format!("Option '{name} <value>' argument missing"))
        };
        match flag {
            "-h" | "--help" => a.help = true,
            "-v" | "--version" => a.version = true,
            "-c" | "--config" => a.config = Some(value("-c, --config")?),
            "-o" | "--out" => a.out = Some(value("-o, --out")?),
            "--sdl" => a.sdl = Some(value("--sdl")?),
            "-p" | "--profile" => a.profile = Some(value("-p, --profile")?),
            "--all-profiles" => a.all_profiles = true,
            "--permission-profile" => a.permission_profile = Some(value("--permission-profile")?),
            "--pretty" => a.pretty = Some(a.pretty != Some(false)),
            "--no-pretty" => a.pretty = Some(false),
            "--gzip" => a.gzip = true,
            "--from-artifact" => a.from_artifact = Some(value("--from-artifact")?),
            "--artifact" => a.artifact = Some(value("--artifact")?),
            "--sorted" => a.sorted = true,
            "--strict" => {}
            "--no-strict" => a.strict = false,
            f if f.starts_with('-') => return Err(format!("Unknown option '{f}'")),
            p => positionals.push(p.to_string()),
        }
    }
    if positionals.len() > 1 {
        return Err(format!(
            "expected one command, got {}: {}",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if let Some(name) = positionals.first() {
        if !COMMANDS.contains(&name.as_str()) {
            return Err(format!(
                "unknown command \"{name}\" (expected {})",
                COMMANDS.join(", ")
            ));
        }
    }
    if a.profile.is_some() && a.all_profiles {
        return Err("--profile and --all-profiles are mutually exclusive".into());
    }
    a.command = positionals
        .into_iter()
        .next()
        .unwrap_or_else(|| "build".into());
    Ok(a)
}

/// gqlize `loadConfig`, for the data half: `-c <path>`, else the first
/// [`CONFIG_NAMES`] file in `cwd` or a parent (or a `package.json` whose
/// `gqlize` key points at one). `None` without one: the app's profiles
/// alone. With the directory paths in it resolve against.
pub fn load_config_file(
    explicit: Option<&str>,
    cwd: &Path,
) -> Result<Option<(ConfigFile, PathBuf)>, String> {
    let path = match explicit {
        Some(p) => {
            let p = cwd.join(p);
            if !p.exists() {
                return Err(format!("config file not found: {}", p.display()));
            }
            Some(p)
        }
        None => find_config(cwd),
    };
    let Some(mut path) = path else {
        return Ok(None);
    };
    if path.file_name().is_some_and(|n| n == "package.json") {
        let pkg: serde_json::Value = serde_json::from_slice(
            &std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?,
        )
        .map_err(|e| format!("{}: {e}", path.display()))?;
        let pointer = &pkg["gqlize"];
        let target = pointer
            .as_str()
            .or_else(|| pointer["config"].as_str())
            .ok_or_else(|| {
                format!(
                    "{}#gqlize must be a path to a config file (or {{\"config\": \"<path>\"}})",
                    path.display()
                )
            })?;
        path = path.parent().unwrap_or(cwd).join(target);
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("gqlize: failed to load config {}: {e}", path.display()))?;
    let file: ConfigFile = serde_json::from_str(&text)
        .map_err(|e| format!("gqlize: failed to load config {}: {e}", path.display()))?;
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    Ok(Some((file, dir)))
}

fn find_config(cwd: &Path) -> Option<PathBuf> {
    let mut dir = Some(cwd);
    while let Some(d) = dir {
        for name in CONFIG_NAMES {
            let candidate = d.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        let pkg = d.join("package.json");
        if let Ok(text) = std::fs::read_to_string(&pkg) {
            if serde_json::from_str::<serde_json::Value>(&text)
                .is_ok_and(|v| v.get("gqlize").is_some_and(|g| !g.is_null()))
            {
                return Some(pkg);
            }
        }
        dir = d.parent();
    }
    None
}

/// gqlize `withSuffix`: `schema.json` + `admin` → `schema.admin.json`.
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let name = match path.extension() {
        Some(ext) => format!("{stem}.{suffix}.{}", ext.to_string_lossy()),
        None => format!("{stem}.{suffix}"),
    };
    path.with_file_name(name)
}

/// gqlize `resolveProfiles`: the profiles a command runs for, the app's
/// profiles overlaid with the config file's, with the command line's
/// overrides.
fn resolve_profiles(
    config: &CliConfig,
    args: &Args,
    file: Option<&(ConfigFile, PathBuf)>,
    cwd: &Path,
) -> Result<Vec<ResolvedProfile>, String> {
    let dir = file.map(|(_, d)| d.as_path()).unwrap_or(cwd);
    let resolve = |p: &str| -> PathBuf { dir.join(p) };
    let code_root = config.profiles.iter().find(|p| p.name.is_none());
    let empty = ProfileFile::default();
    let file_root = file.map(|(f, _)| &f.root).unwrap_or(&empty);
    // a value: the config file's, else the app's
    let pick_path = |f: &Option<String>, c: Option<&Option<PathBuf>>| -> Option<PathBuf> {
        f.as_deref()
            .map(resolve)
            .or_else(|| c.and_then(|c| c.clone()).map(|p| dir.join(p)))
    };
    let root_out = pick_path(&file_root.out, code_root.map(|p| &p.out));
    let root_sdl = pick_path(&file_root.sdl, code_root.map(|p| &p.sdl));
    let root_options = code_root.map(|p| p.options.clone()).unwrap_or_default();
    // profile names: the config file's, then the app's
    let mut names: Vec<String> = file
        .map(|(f, _)| f.profiles.keys().cloned().collect())
        .unwrap_or_default();
    for p in &config.profiles {
        if let Some(n) = &p.name {
            if !names.contains(n) {
                names.push(n.clone());
            }
        }
    }
    let build = |name: Option<&str>| -> ResolvedProfile {
        let code = match name {
            Some(n) => config
                .profiles
                .iter()
                .find(|p| p.name.as_deref() == Some(n)),
            None => code_root,
        };
        let data = match name {
            Some(n) => file.and_then(|(f, _)| f.profiles.get(n)).unwrap_or(&empty),
            None => file_root,
        };
        let base_out = root_out
            .clone()
            .unwrap_or_else(|| resolve("./gqlize.schema.json"));
        let single = !args.all_profiles;
        let out = (single.then(|| args.out.as_deref().map(resolve)).flatten())
            .or_else(|| pick_path(&data.out, code.map(|p| &p.out)))
            .unwrap_or_else(|| match name {
                Some(n) => with_suffix(&base_out, n),
                None => base_out.clone(),
            });
        let sdl = (single.then(|| args.sdl.as_deref().map(resolve)).flatten())
            .or_else(|| pick_path(&data.sdl, code.map(|p| &p.sdl)))
            .or_else(|| match (name, &root_sdl) {
                (Some(n), Some(s)) => Some(with_suffix(s, n)),
                (None, s) => s.clone(),
                _ => None,
            });
        let text = |f: &Option<String>,
                    c: Option<&Option<String>>,
                    r: &Option<String>,
                    rc: Option<&Option<String>>| {
            f.clone()
                .or_else(|| c.and_then(|c| c.clone()))
                .or_else(|| r.clone())
                .or_else(|| rc.and_then(|c| c.clone()))
        };
        let out = if args.gzip && out.extension().is_none_or(|e| e != "gz") {
            PathBuf::from(format!("{}.gz", out.display()))
        } else {
            out
        };
        ResolvedProfile {
            name: name.map(str::to_string),
            options: code
                .map(|p| p.options.clone())
                .unwrap_or_else(|| root_options.clone()),
            permission_profile: args
                .permission_profile
                .clone()
                .or_else(|| {
                    text(
                        &data.permission_profile,
                        code.map(|p| &p.permission_profile),
                        &file_root.permission_profile,
                        code_root.map(|p| &p.permission_profile),
                    )
                })
                .or_else(|| name.map(str::to_string)),
            id_profile: text(
                &data.id_profile,
                code.map(|p| &p.id_profile),
                &file_root.id_profile,
                code_root.map(|p| &p.id_profile),
            ),
            cursor_profile: text(
                &data.cursor_profile,
                code.map(|p| &p.cursor_profile),
                &file_root.cursor_profile,
                code_root.map(|p| &p.cursor_profile),
            ),
            out,
            sdl,
            pretty: args
                .pretty
                .or(data.pretty)
                .or(code.and_then(|p| p.pretty))
                .or(file_root.pretty)
                .or(code_root.and_then(|p| p.pretty))
                .unwrap_or(false),
        }
    };
    if args.all_profiles {
        if names.is_empty() {
            return Err("--all-profiles was given but the config declares no `profiles`".into());
        }
        return Ok(names.iter().map(|n| build(Some(n))).collect());
    }
    if let Some(name) = &args.profile {
        if !names.contains(name) {
            return Err(format!(
                "unknown profile \"{name}\"{}",
                if names.is_empty() {
                    " (config declares none)".to_string()
                } else {
                    format!(" (config declares {})", names.join(", "))
                }
            ));
        }
        return Ok(vec![build(Some(name))]);
    }
    Ok(vec![build(None)])
}

fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / 1024.0 / 1024.0)
    }
}

/// The first few differing lines of two SDLs.
fn first_diff(a: &str, b: &str) -> String {
    let (left, right): (Vec<&str>, Vec<&str>) = (a.split('\n').collect(), b.split('\n').collect());
    let mut lines = Vec::new();
    for i in 0..left.len().max(right.len()) {
        if lines.len() >= 6 {
            break;
        }
        let (l, r) = (left.get(i), right.get(i));
        if l != r {
            lines.push(format!(
                "  {} live:     {}",
                i + 1,
                l.unwrap_or(&"<end of file>")
            ));
            lines.push(format!(
                "  {} artifact: {}",
                i + 1,
                r.unwrap_or(&"<end of file>")
            ));
        }
    }
    lines.join("\n")
}

fn label(p: &ResolvedProfile) -> String {
    p.name
        .as_ref()
        .map(|n| format!("{n}: "))
        .unwrap_or_default()
}

fn command(
    config: &CliConfig,
    args: &Args,
    out: &mut dyn Write,
    err: &mut dyn Write,
) -> Result<i32, String> {
    let registry = &config.registry;
    let cwd = std::env::current_dir().unwrap_or_default();
    let file = load_config_file(args.config.as_deref(), &cwd)?;
    let profiles = resolve_profiles(config, args, file.as_ref(), &cwd)?;
    match args.command.as_str() {
        "build" => {
            for p in &profiles {
                let r = snapshot::build_artifact(
                    registry,
                    &p.options,
                    &p.out,
                    &BuildArtifactOptions {
                        profiles: p.profiles(),
                        sdl: p.sdl.clone(),
                        pretty: p.pretty,
                    },
                )?;
                let _ = writeln!(
                    out,
                    "{}{} — {} types, {} fields, {}{}",
                    label(p),
                    p.out.display(),
                    r.type_count,
                    r.field_count,
                    format_bytes(r.bytes),
                    if r.gzip { " (gzip)" } else { "" }
                );
                if let (Some(path), Some(bytes)) = (&p.sdl, r.sdl_bytes) {
                    let _ = writeln!(
                        out,
                        "{}{} — SDL sidecar, {}",
                        label(p),
                        path.display(),
                        format_bytes(bytes)
                    );
                }
            }
            Ok(0)
        }
        "print" => {
            let p = &profiles[0];
            let schema = match &args.from_artifact {
                Some(path) => snapshot::load_schema(
                    std::path::Path::new(path),
                    registry,
                    &p.options,
                    &snapshot::LoadOptions {
                        profiles: p.profiles(),
                        ..Default::default()
                    },
                )?,
                None => crate::try_build(registry, &p.options)?,
            };
            let schema = if args.sorted { schema.sorted() } else { schema };
            let _ = writeln!(out, "{}", schema.sdl());
            Ok(0)
        }
        "check" => {
            let mut failed = false;
            for p in &profiles {
                let path = args
                    .artifact
                    .as_ref()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| p.out.clone());
                let l = label(p);
                let artifact = match snapshot::read_snapshot(&path) {
                    Ok(a) => a,
                    Err(e) => {
                        let _ = writeln!(err, "{l}{e}");
                        failed = true;
                        continue;
                    }
                };
                let Some(fp) = &artifact.fingerprint() else {
                    let _ = writeln!(err, "{l}{} has no fingerprint — rebuild it", path.display());
                    failed = true;
                    continue;
                };
                let live = snapshot::fingerprint(registry, &p.options, &p.profiles());
                let drift = snapshot::compare_fingerprints(Some(fp), Some(&live));
                if !drift.is_empty() {
                    let _ = writeln!(
                        err,
                        "{l}{} is stale — {} differ from the live definitions",
                        path.display(),
                        drift.join(", ")
                    );
                    failed = true;
                    continue;
                }
                if !args.strict {
                    let _ = writeln!(
                        out,
                        "{l}{} — fingerprint ok (not strict: permission drift is not covered)",
                        path.display()
                    );
                    continue;
                }
                let live = crate::try_build(registry, &p.options)?.sorted().sdl();
                let rebuilt = snapshot::materialize_schema(&artifact, registry, &p.options)?
                    .sorted()
                    .sdl();
                if live != rebuilt {
                    let _ = writeln!(
                        err,
                        "{l}{} does not match a live build:\n{}",
                        path.display(),
                        first_diff(&live, &rebuilt)
                    );
                    failed = true;
                    continue;
                }
                let _ = writeln!(out, "{l}{} — ok", path.display());
            }
            Ok(if failed { 1 } else { 0 })
        }
        "rls:sql" => {
            let sql = ormize::rls::ddl::generate_rls_sql(
                registry,
                &ormize::rls::ddl::RlsSqlOptions {
                    manage_roles: config.manage_roles,
                    ..Default::default()
                },
            )
            .map_err(|e| e.to_string())?;
            let _ = writeln!(out, "{sql}");
            Ok(0)
        }
        other => Err(format!("unknown command \"{other}\"")),
    }
}

/// gqlize `run`: the exit code.
pub fn run(config: &CliConfig, argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let args = match parse_args(argv) {
        Ok(a) => a,
        Err(e) => {
            let _ = writeln!(err, "{e}\n\n{HELP}");
            return 2;
        }
    };
    if args.version {
        // gqlize prints its own `VERSION`: the gqlize this crate reproduces
        let _ = writeln!(out, "{}", crate::snapshot::GQLIZE_VERSION);
        return 0;
    }
    if args.help {
        let _ = writeln!(out, "{HELP}");
        return 0;
    }
    match command(config, &args, out, err) {
        Ok(code) => code,
        Err(e)
            if e.starts_with("unknown profile")
                || e.starts_with("--all-profiles")
                || e.starts_with("config file not found") =>
        {
            let _ = writeln!(err, "gqlize: {e}");
            2
        }
        Err(e) => {
            let _ = writeln!(err, "{e}");
            1
        }
    }
}

/// Run with the process's arguments and exit with the result.
pub fn main(config: CliConfig) -> ! {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let code = run(
        &config,
        &argv,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    );
    std::process::exit(code)
}
