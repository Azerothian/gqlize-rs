//! PostGIS geometry columns (`["GEOMETRY", "POINT", 3857]`, ormize's
//! `geometry` module) through GraphQL: `GQLTJson` in and out, the GeoJSON
//! round-tripping exactly, and `withinDistance` in the where input. The
//! schema checks run everywhere; the round trip needs `GQLIZE_PG_URL`
//! (`postgres://user:pass@host:port`, a server with PostGIS available and a
//! role that may create databases) and is skipped without.

use std::sync::Arc;

use gqlize::engine::Engine;
use gqlize::exec::{Executor, Request};
use gqlize::SchemaOptions;
use ormize::{Definition, Registry};
use sea_orm::{ConnectOptions, ConnectionTrait, Database};
use serde_json::{json, Value};

fn registry() -> Registry {
    let defs: Vec<Definition> = serde_json::from_value(json!([
        {
            "name": "Client",
            "define": {
                "name": { "type": "STRING", "allowNull": false },
                "position": { "type": ["GEOMETRY", "POINT", 3857], "allowNull": true }
            },
            "relationships": [
                { "type": "hasMany", "model": "Location", "name": "locations", "options": { "foreignKey": "clientId" } }
            ]
        },
        {
            "name": "Location",
            "define": { "position": { "type": ["GEOMETRY", "POINT", 3857], "allowNull": true } },
            "relationships": [ { "type": "belongsTo", "model": "Client", "name": "client" } ]
        }
    ]))
    .expect("definitions");
    Registry::new(defs).expect("registry")
}

const GEOJSON: &str = r#"{"type":"Point","coordinates":[153.0251,-27.4698],"crs":{"type":"name","properties":{"name":"EPSG:3857"}}}"#;

#[test]
fn geometry_fields_are_json_with_within_distance() {
    let sdl = gqlize::build(&registry(), &SchemaOptions::default()).sdl();
    assert!(sdl.contains("  position: GQLTJson\n"), "{sdl}");
    let input = sdl
        .split("input GQLTQueryClientWhereposition {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .expect("the position where input");
    assert!(input.contains("  eq: GQLTJson\n"), "{input}");
    assert!(
        input.contains("  withinDistance: GQLTJson\n"),
        "geometry fields take withinDistance: {input}"
    );
    // other JSON fields do not
    let name_input = sdl
        .split("input GQLTQueryClientWherename {")
        .nth(1)
        .and_then(|s| s.split('}').next())
        .unwrap();
    assert!(!name_input.contains("withinDistance"));
}

async fn gql(exec: &Executor, query: &str, vars: Value) -> Value {
    let vars = vars.as_object().cloned().unwrap_or_default();
    exec.execute(Request::new(query).variables(vars))
        .await
        .to_json()
}

#[tokio::test]
async fn geojson_round_trips_on_postgis() {
    let Some(url) = std::env::var("GQLIZE_PG_URL")
        .ok()
        .filter(|u| !u.is_empty())
    else {
        eprintln!("skipped: set GQLIZE_PG_URL to run the PostGIS test");
        return;
    };
    let db = format!("gqlize_geometry_{}", std::process::id());
    let admin = Database::connect(format!("{url}/postgres")).await.unwrap();
    admin
        .execute_unprepared(&format!("CREATE DATABASE \"{db}\""))
        .await
        .unwrap();
    let mut opts = ConnectOptions::new(format!("{url}/{db}"));
    opts.max_connections(2).sqlx_logging(false);
    let conn = Database::connect(opts).await.unwrap();

    let task_conn = conn.clone();
    let result = std::panic::AssertUnwindSafe(async move {
        let conn = task_conn;
        // the app's migration creates the extension; ormize never does
        conn.execute_unprepared("CREATE EXTENSION IF NOT EXISTS postgis")
            .await
            .unwrap();
        let registry = Arc::new(registry());
        registry
            .check_backend(ormize::adapter::Backend::Postgres)
            .unwrap();
        for m in registry.models.values() {
            let t = m
                .entity
                .as_ref()
                .unwrap()
                .0
                .try_create_table(ormize::adapter::Backend::Postgres)
                .unwrap();
            conn.execute(&t).await.unwrap();
        }
        let exec = Executor::new(
            gqlize::build(&registry, &SchemaOptions::default()),
            Arc::new(Engine::new(registry.clone(), conn.clone())),
        );
        let geo: Value = serde_json::from_str(GEOJSON).unwrap();

        // create (with a nested create), as variables and as a literal
        let created = gql(
            &exec,
            r#"mutation ($p: GQLTJson) { models { Client(create: [
                { name: "hq", position: $p, locations: { create: [{ position: { type: "Point", coordinates: [10, 20] } }] } },
                { name: "nowhere" }
            ]) { name position locations { edges { node { position } } } } } }"#,
            json!({ "p": geo }),
        )
        .await;
        assert_eq!(created["errors"], Value::Null, "{created}");
        let hq = &created["data"]["models"]["Client"][0];
        // byte for byte: the shape the old app accepted and returned
        assert_eq!(serde_json::to_string(&hq["position"]).unwrap(), GEOJSON);
        assert_eq!(
            hq["locations"]["edges"][0]["node"]["position"],
            json!({ "type": "Point", "coordinates": [10, 20], "crs": { "type": "name", "properties": { "name": "EPSG:3857" } } })
        );
        assert_eq!(
            created["data"]["models"]["Client"][1]["position"],
            Value::Null
        );

        // read back, filtered by withinDistance (metres in 3857)
        let near = gql(
            &exec,
            r#"query ($w: GQLTJson) { models { Client(where: { position: { withinDistance: $w } }) { total edges { node { name position } } } } }"#,
            json!({ "w": { "geometry": { "type": "Point", "coordinates": [153, -27.5] }, "distance": 100 } }),
        )
        .await;
        assert_eq!(near["errors"], Value::Null, "{near}");
        let c = &near["data"]["models"]["Client"];
        assert_eq!(c["total"], json!(1));
        assert_eq!(
            serde_json::to_string(&c["edges"][0]["node"]["position"]).unwrap(),
            GEOJSON
        );
        let nulls = gql(
            &exec,
            "{ models { Client(where: { position: { eq: null } }) { edges { node { name } } } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            nulls["data"]["models"]["Client"]["edges"],
            json!([{ "node": { "name": "nowhere" } }])
        );

        // update writes it back the same way
        let updated = gql(
            &exec,
            r#"mutation ($p: GQLTJson) { models { Client(update: [{ where: { name: { eq: "nowhere" } }, input: { position: $p } }]) { position } } }"#,
            json!({ "p": geo }),
        )
        .await;
        assert_eq!(
            serde_json::to_string(&updated["data"]["models"]["Client"][0]["position"]).unwrap(),
            GEOJSON
        );

        // not filterable by equality, not sortable
        let eq = gql(
            &exec,
            r#"query ($p: GQLTJson) { models { Client(where: { position: { eq: $p } }) { total } } }"#,
            json!({ "p": geo }),
        )
        .await;
        assert_eq!(
            eq["errors"][0]["message"],
            json!("`Client.position` is a geometry column: it can only be filtered by `withinDistance` or a null check, not `eq`")
        );
        let sorted = gql(
            &exec,
            "{ models { Client(orderBy: [positionASC]) { edges { node { name } } } } }",
            json!({}),
        )
        .await;
        assert_eq!(
            sorted["errors"][0]["message"],
            json!("`Client.position` is a geometry column: it cannot be sorted")
        );
    });
    let outcome = tokio::spawn(result.0).await;
    conn.close().await.ok();
    admin
        .execute_unprepared(&format!("DROP DATABASE IF EXISTS \"{db}\" WITH (FORCE)"))
        .await
        .ok();
    if let Err(e) = outcome {
        std::panic::resume_unwind(e.into_panic());
    }
}
