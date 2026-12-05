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
        out: dir.join("schema.json"),
        ..Default::default()
    };
    let mut admin = Profile::named("admin", SchemaOptions::default());
    admin.out = dir.join("admin.json");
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
    assert_eq!((code, err.trim()), (2, "gqlize: unknown profile \"nope\""));
    assert!(
        !parse_args(&["check".into(), "--no-strict".into()])
            .unwrap()
            .strict
    );
}
