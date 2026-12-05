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
use std::path::PathBuf;
use std::sync::Arc;

use ormize::model::Registry;

use crate::schema::SchemaOptions;
use crate::snapshot::{self, BuildArtifactOptions, FingerprintOptions};

/// One schema the app builds (gqlize's config `profiles`).
#[derive(Clone)]
pub struct Profile {
    /// `None`: the default profile.
    pub name: Option<String>,
    pub options: SchemaOptions,
    /// Artifact path (default `./gqlize.schema.json`).
    pub out: PathBuf,
    /// Also write the SDL here.
    pub sdl: Option<PathBuf>,
    pub pretty: bool,
    pub permission_profile: Option<String>,
    pub id_profile: Option<String>,
    pub cursor_profile: Option<String>,
}

impl Default for Profile {
    fn default() -> Self {
        Profile {
            name: None,
            options: SchemaOptions::default(),
            out: PathBuf::from("gqlize.schema.json"),
            sdl: None,
            pretty: false,
            permission_profile: None,
            id_profile: None,
            cursor_profile: None,
        }
    }
}

impl Profile {
    pub fn named(name: impl Into<String>, options: SchemaOptions) -> Self {
        let name = name.into();
        Profile {
            out: PathBuf::from(format!("gqlize.{name}.schema.json")),
            name: Some(name),
            options,
            ..Default::default()
        }
    }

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
            "-c" | "--config" => {
                value("-c, --config")?;
            }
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

/// The profiles a command runs for, with the command line's overrides.
fn resolve_profiles(config: &CliConfig, args: &Args) -> Result<Vec<Profile>, String> {
    let mut chosen: Vec<Profile> = if let Some(name) = &args.profile {
        match config
            .profiles
            .iter()
            .find(|p| p.name.as_deref() == Some(name))
        {
            Some(p) => vec![p.clone()],
            None => return Err(format!("unknown profile \"{name}\"")),
        }
    } else if args.all_profiles {
        let named: Vec<Profile> = config
            .profiles
            .iter()
            .filter(|p| p.name.is_some())
            .cloned()
            .collect();
        if named.is_empty() {
            return Err("--all-profiles: the config has no named profiles".into());
        }
        named
    } else {
        vec![config
            .profiles
            .iter()
            .find(|p| p.name.is_none())
            .or(config.profiles.first())
            .cloned()
            .unwrap_or_default()]
    };
    for p in chosen.iter_mut() {
        if let Some(id) = &args.permission_profile {
            p.permission_profile = Some(id.clone());
        }
        if let Some(out) = &args.out {
            p.out = PathBuf::from(out);
        }
        if let Some(sdl) = &args.sdl {
            p.sdl = Some(PathBuf::from(sdl));
        }
        if let Some(pretty) = args.pretty {
            p.pretty = pretty;
        }
        if args.gzip && p.out.extension().is_none_or(|e| e != "gz") {
            p.out = PathBuf::from(format!("{}.gz", p.out.display()));
        }
    }
    Ok(chosen)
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

fn label(p: &Profile) -> String {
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
    let profiles = resolve_profiles(config, args)?;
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
                let Some(fp) = &artifact.fingerprint else {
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
                let rebuilt = snapshot::materialize_schema(&artifact, &p.options)?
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
        let _ = writeln!(out, "{}", env!("CARGO_PKG_VERSION"));
        return 0;
    }
    if args.help {
        let _ = writeln!(out, "{HELP}");
        return 0;
    }
    match command(config, &args, out, err) {
        Ok(code) => code,
        Err(e) if e.starts_with("unknown profile") || e.starts_with("--all-profiles") => {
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
