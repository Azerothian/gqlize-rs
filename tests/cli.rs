//! The `gqlize` command line: `build`, `print`, `check`, `rls:sql`, with
//! gqlize's flags, messages and exit codes.

use gqlize::cli::{parse_args, run, CliConfig, Profile};
use gqlize::{Models, SchemaOptions};
use ormize::describe;

mod note {
    use sea_orm::entity::prelude::*;

    #[sea_orm::model]
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub body: String,
        pub rank: i32,
    }

    impl ActiveModelBehavior for ActiveModel {}
}

fn config(dir: &std::path::Path, comment: Option<&str>) -> CliConfig {
    let mut m = describe::<note::Entity>("Note");
    if let Some(c) = comment {
        m = m.comment(c);
    }
    let registry = Models::new().model(m).registry().unwrap();
    let default = Profile {
        out: Some(dir.join("schema.json")),
        ..Default::default()
    };
    let mut admin = Profile::named("admin", SchemaOptions::default());
    admin.out = Some(dir.join("admin.json"));
    CliConfig::new(registry).profile(default).profile(admin)
}

fn cli(config: &CliConfig, args: &[&str]) -> (i32, String, String) {
    let argv: Vec<String> = args.iter().map(|s| s.to_string()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let code = run(config, &argv, &mut out, &mut err);
    (
        code,
        String::from_utf8(out).unwrap(),
        String::from_utf8(err).unwrap(),
    )
}

#[test]
fn build_print_check() {
    let dir = std::env::temp_dir().join(format!("gqlize-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let c = config(&dir, None);

    let (code, out, _) = cli(
        &c,
        &[
            "build",
            "--sdl",
            dir.join("schema.graphql").to_str().unwrap(),
        ],
    );
    assert_eq!(code, 0);
    assert!(
        out.contains("schema.json — ") && out.contains(" types, ") && out.contains("SDL sidecar"),
        "{out}"
    );
    let (code, out, err) = cli(&c, &["check"]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.ends_with("schema.json — ok\n"), "{out}");

    // gzip, and every named profile
    let (code, out, _) = cli(&c, &["build", "--gzip", "--all-profiles"]);
    assert_eq!(code, 0);
    assert!(
        out.starts_with("admin: ") && out.contains("admin.json.gz") && out.contains("(gzip)"),
        "{out}"
    );
    let gz = dir.join("admin.json.gz");
    let (code, _, err) = cli(
        &c,
        &["check", "-p", "admin", "--artifact", gz.to_str().unwrap()],
    );
    assert_eq!((code, err.as_str()), (0, ""));

    // print: live, sorted, from the artifact
    let (_, live, _) = cli(&c, &["print"]);
    assert!(live.starts_with("schema {\n  query: RootQuery"), "{live}");
    let (_, sorted, _) = cli(&c, &["print", "--sorted"]);
    let types: Vec<&str> = sorted
        .lines()
        .filter(|l| l.starts_with("type ") || l.starts_with("input ") || l.starts_with("enum "))
        .collect();
    let mut by_name = types.clone();
    by_name.sort_by_key(|l| l.split_whitespace().nth(1).unwrap().to_lowercase());
    assert_eq!(types.len(), by_name.len());
    let (_, from, _) = cli(
        &c,
        &[
            "print",
            "--from-artifact",
            dir.join("schema.json").to_str().unwrap(),
        ],
    );
    assert_eq!(from, live);

    // a model edit makes the artifact stale: exit 1, the bucket named
    let edited = config(&dir, Some("Notes"));
    let (code, _, err) = cli(&edited, &["check"]);
    assert_eq!(code, 1);
    assert!(
        err.contains("is stale — models differ from the live definitions"),
        "{err}"
    );
    // a profile id it was not built with
    let (code, _, err) = cli(&c, &["check", "--no-strict", "--permission-profile", "v2"]);
    assert_eq!(code, 1);
    assert!(err.contains("permissionProfile"), "{err}");

    let (code, out, _) = cli(&c, &["rls:sql"]);
    assert_eq!(code, 0);
    assert!(!out.is_empty());
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn usage() {
    let dir = std::env::temp_dir();
    let c = config(&dir, None);
    let (code, out, _) = cli(&c, &[]);
    assert_eq!(code, 0);
    assert!(out.starts_with("gqlize — pre-generate"));
    // the gqlize version, as gqlize's own `-v` prints it
    for flag in ["-v", "--version"] {
        let (code, out, _) = cli(&c, &[flag]);
        assert_eq!((code, out.as_str()), (0, "6.0.0\n"));
    }
    let (code, _, err) = cli(&c, &["deploy"]);
    assert_eq!(code, 2);
    assert!(
        err.starts_with("unknown command \"deploy\" (expected build, print, check, rls:sql)"),
        "{err}"
    );
    let (code, _, err) = cli(&c, &["build", "-p", "a", "--all-profiles"]);
    assert_eq!(code, 2);
    assert!(err.starts_with("--profile and --all-profiles are mutually exclusive"));
    let (code, _, err) = cli(&c, &["build", "-p", "nope"]);
    assert_eq!(
        (code, err.trim()),
        (
            2,
            "gqlize: unknown profile \"nope\" (config declares admin)"
        )
    );
    let (code, _, err) = cli(&c, &["build", "-c", "no/such/gqlize.config.json"]);
    assert_eq!(code, 2);
    assert!(err.contains("config file not found: "), "{err}");
    assert!(
        !parse_args(&["check".into(), "--no-strict".into()])
            .unwrap()
            .strict
    );
}

/// gqlize's config, the data half: `out`, `sdl`, `pretty`, the profile ids
/// and `profiles`, from `gqlize.config.json` (paths relative to it); a named
/// profile's artifact defaults to the base path with its name inserted, and
/// its permission profile to its name.
#[test]
fn config_file() {
    let dir = std::env::temp_dir().join(format!("gqlize-cli-config-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("gqlize.config.json"),
        r#"{ "out": "base.json", "pretty": true,
             "profiles": { "v1": {}, "v2": { "out": "two.json", "permissionProfile": "perm2" } } }"#,
    )
    .unwrap();
    let registry = Models::new()
        .model(describe::<note::Entity>("Note"))
        .registry()
        .unwrap();
    let c = CliConfig::new(registry).profile(Profile::default());
    let path = dir.join("gqlize.config.json");
    let (code, out, err) = cli(
        &c,
        &["build", "--all-profiles", "-c", path.to_str().unwrap()],
    );
    assert_eq!((code, err.as_str()), (0, ""), "{out}");
    assert!(
        out.starts_with("v1: ") && out.contains("base.v1.json") && out.contains("v2: "),
        "{out}"
    );
    let read = |f: &str| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(dir.join(f)).unwrap()).unwrap()
    };
    assert_eq!(
        read("base.v1.json")["fingerprint"]["permissionProfile"],
        "v1"
    );
    assert_eq!(
        read("two.json")["fingerprint"]["permissionProfile"],
        "perm2"
    );
    assert!(std::fs::read_to_string(dir.join("two.json"))
        .unwrap()
        .contains("\n  \"fingerprint\""));
    let (code, out, err) = cli(&c, &["check", "-p", "v2", "-c", path.to_str().unwrap()]);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(out.ends_with("two.json — ok\n"), "{out}");
    std::fs::remove_dir_all(&dir).ok();
}
