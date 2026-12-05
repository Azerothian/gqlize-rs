//! `validate()` against graphql-js 17.0.2: the validation errors gqlize
//! returned for `tests/conformance/fixtures/errors.json`.

use std::path::PathBuf;

use gqlize::gql::parser::parse;
use gqlize::gql::validate::{did_you_mean, suggestion_list, validate};
use gqlize::{Definition, Registry, SchemaOptions};
use serde_json::{json, Value};

fn read(rel: &str) -> Value {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel);
    serde_json::from_str(
        &std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display())),
    )
    .unwrap()
}

/// Cases whose errors graphql-js reports from execution (operation selection
/// and variable coercion), not validation.
const EXECUTION_ERRORS: &[&str] = &[
    "multiple ops no name",
    "unknown operation name",
    "variable missing value",
    "variable wrong value",
    "variable input object bad",
    "int output range",
    "float variable to int",
    "enum variable bad",
];

fn schema() -> gqlize::Schema {
    let fixture = read("tests/conformance/fixtures/errors.json");
    let defs: Vec<Definition> = serde_json::from_value(fixture["definitions"].clone()).unwrap();
    let registry = Registry::new(defs).unwrap();
    gqlize::build(&registry, &SchemaOptions::default())
}

fn errors_json(errors: &[gqlize::gql::GqlError]) -> Value {
    Value::Array(errors.iter().map(|e| e.to_json()).collect())
}

#[test]
fn errors_fixture_matches_graphql_js() {
    let fixture = read("tests/conformance/fixtures/errors.json");
    let golden = read("tests/conformance/golden/errors.json");
    let schema = schema();
    let cases = fixture["cases"].as_array().unwrap();
    let goldens = golden["cases"].as_array().unwrap();
    assert_eq!(cases.len(), goldens.len());
    let (mut checked, mut clean, mut failures) = (0, 0, Vec::new());
    for (case, gold) in cases.iter().zip(goldens) {
        let name = case["name"].as_str().unwrap();
        assert_eq!(gold["name"], case["name"]);
        let query = case["query"].as_str().unwrap();
        let Ok(doc) = parse(query) else {
            continue; // a syntax error: not a validation case
        };
        let hide = case.get("hideSuggestions") == Some(&json!(true));
        let ours = errors_json(&gqlize::gql::validate::with_hidden_suggestions(
            hide,
            || validate(&schema, &doc, query),
        ));
        let response = &gold["response"];
        let expected = if response.get("data").is_some() || EXECUTION_ERRORS.contains(&name) {
            clean += 1;
            json!([])
        } else {
            checked += 1;
            response["errors"].clone()
        };
        if ours != expected {
            failures.push(format!(
                "{name}:\n  ours:     {ours}\n  graphql-js: {expected}"
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} case(s) differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
    assert!(checked >= 40, "only {checked} validation cases checked");
    assert!(clean >= 10, "only {clean} clean cases checked");
}

fn validate_str(query: &str) -> Vec<String> {
    let doc = parse(query).unwrap();
    validate(&schema(), &doc, query)
        .into_iter()
        .map(|e| e.message)
        .collect()
}

#[test]
fn suggestion_list_matches_graphql_js() {
    // expected values: graphql-js 17.0.2's suggestionList run under node
    let none = Vec::<String>::new();
    assert_eq!(suggestion_list("", &["a"]), vec!["a"]);
    assert_eq!(suggestion_list("a", &[]), none);
    assert_eq!(suggestion_list("abc", &["a"]), vec!["a"]);
    assert_eq!(
        suggestion_list("GraphQl", &["graphics", "SQL", "GraphQL", "quarks", "mark"]),
        vec!["GraphQL", "graphics"]
    );
    assert_eq!(suggestion_list("GRAPHQL", &["graphql"]), vec!["graphql"]);
    assert_eq!(suggestion_list("a", &["A"]), vec!["A"]);
    assert_eq!(suggestion_list("a", &["a", "A"]), vec!["a", "A"]);
    assert_eq!(suggestion_list("ab", &["ba"]), vec!["ba"]);
    assert_eq!(suggestion_list("ab", &["ca"]), none);
    assert_eq!(
        suggestion_list("abc", &["ab", "ac", "ba"]),
        vec!["ab", "ac", "ba"]
    );
    assert_eq!(
        suggestion_list("abc", &["abc", "a", "ab"]),
        vec!["abc", "ab", "a"]
    );
    assert_eq!(
        suggestion_list("aaab", &["aaabc", "aaa", "aaab", "aaaa"]),
        vec!["aaab", "aaa", "aaaa", "aaabc"]
    );
    assert_eq!(
        suggestion_list("test", &["test1", "test2", "test10"]),
        vec!["test1", "test2", "test10"]
    );
    // ties in natural order, not plain string order
    assert_eq!(
        suggestion_list("item", &["item10", "item9", "item2"]),
        vec!["item2", "item9", "item10"]
    );
    // a duplicated option is suggested once
    assert_eq!(suggestion_list("ab", &["ab", "ab"]), vec!["ab"]);
}

#[test]
fn did_you_mean_formats_like_graphql_js() {
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    assert_eq!(did_you_mean(None, &[]), "");
    assert_eq!(did_you_mean(None, &s(&["a"])), " Did you mean \"a\"?");
    assert_eq!(
        did_you_mean(None, &s(&["a", "b"])),
        " Did you mean \"a\" or \"b\"?"
    );
    assert_eq!(
        did_you_mean(None, &s(&["a", "b", "c"])),
        " Did you mean \"a\", \"b\", or \"c\"?"
    );
    assert_eq!(
        did_you_mean(None, &s(&["a", "b", "c", "d", "e", "f"])),
        " Did you mean \"a\", \"b\", \"c\", \"d\", or \"e\"?"
    );
    assert_eq!(
        did_you_mean(Some("the enum value"), &s(&["x"])),
        " Did you mean the enum value \"x\"?"
    );
}

#[test]
fn subtle_rules() {
    // the `__schema` / `__type` meta fields are only on the query root
    assert_eq!(
        validate_str("{ models { __schema { queryType { name } } } }"),
        vec!["Cannot query field \"__schema\" on type \"QueryModels\"."]
    );
    // a variable in a nullable position with a non-null default is fine; in a
    // non-null position without a default it is not
    assert!(validate_str("query Q($i: ID = \"x\") { node(id: $i) { id } }").is_empty());
    assert_eq!(
        validate_str("query Q($i: ID) { node(id: $i) { id } }"),
        vec!["Variable \"$i\" of type \"ID\" used in position expecting type \"ID!\"."]
    );
    // directive arguments: unknown, missing
    assert_eq!(
        validate_str("{ models @include(iff: true) { __typename } }"),
        vec![
            "Unknown argument \"iff\" on directive \"@include\". Did you mean \"if\"?",
            "Argument \"@include(if:)\" of type \"Boolean!\" is required, but it was not provided."
        ]
    );
    // values inside a list: each item is checked against the item type
    assert_eq!(
        validate_str("{ models { Task(orderBy: [nameASC, 3]) { total } } }"),
        vec!["Enum \"TaskOrderBy\" cannot represent non-enum value: 3."]
    );
    // a type-system definition name
    assert_eq!(
        validate_str("directive @x on FIELD { models { Task { total } } }"),
        vec!["The \"x\" definition is not executable."]
    );
    // a fragment cycle without a "via"
    assert_eq!(
        validate_str("fragment A on TaskList { ...A } { models { Task { ...A } } }"),
        vec!["Cannot spread fragment \"A\" within itself."]
    );
    // nested overlap reasons
    assert_eq!(
        validate_str("{ models { Task { edges { cursor } edges { cursor: node { id } } } } }"),
        vec!["Fields \"edges\" conflict because subfields \"cursor\" conflict because \"cursor\" and \"node\" are different fields. Use different aliases on the fields to fetch both if this was intentional."]
    );
    // introspection depth
    let deep = "{ __schema { types { fields { type { fields { type { fields { name } } } } } } } }";
    assert_eq!(
        validate_str(deep),
        vec!["Maximum introspection depth exceeded"]
    );
}

/// gqlize `options.validate`: a schema graphql would refuse fails the build,
/// naming the coordinate, unless validation is skipped.
#[test]
fn invalid_schemas_fail_the_build() {
    use gqlize::{ExtendField, Models, SchemaOptions};
    let registry = Models::new().registry().unwrap();
    let mut options = SchemaOptions::default();
    options.extend_query.insert(
        "hello".into(),
        ExtendField::new("Nope", |_| async { Ok(serde_json::json!(null)) }),
    );
    let err = gqlize::try_build(&registry, &options).unwrap_err();
    assert!(
        err.starts_with("gqlize: the generated schema is not a valid GraphQL schema:\n")
            && err.contains("  - Unknown type \"Nope\" in RootQuery.hello."),
        "{err}"
    );
    // `gqlize build` (`build_artifact`) validates too, and writes nothing
    let out = std::env::temp_dir().join(format!("gqlize-invalid-{}.json", std::process::id()));
    let build = |options: &SchemaOptions| {
        gqlize::snapshot::build_artifact(
            &registry,
            options,
            &out,
            &gqlize::snapshot::BuildArtifactOptions::default(),
        )
    };
    let err = build(&options).unwrap_err();
    assert!(
        err.contains("  - Unknown type \"Nope\" in RootQuery.hello."),
        "{err}"
    );
    assert!(!out.exists());
    options.skip_validation = true;
    assert!(gqlize::try_build(&registry, &options).is_ok());
    assert!(build(&options).is_ok());
    std::fs::remove_file(&out).ok();
}
