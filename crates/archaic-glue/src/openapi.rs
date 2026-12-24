//! What a function takes and gives, as OpenAPI 3.1. For people and for the website; no client is generated from it.
use crate::{GlueError, GlueFn};
use archaic_ports::Port;
use schemars::generate::SchemaSettings;
use schemars::{Schema, SchemaGenerator};
use serde_json::{Value, json};

fn json_body(schema: impl Into<Value>) -> Value {
    json!({"application/json": {"schema": schema.into()}})
}

/// What a type looks like.
pub type Shape = fn(&mut SchemaGenerator) -> Schema;

pub fn shape<T: Port>(g: &mut SchemaGenerator) -> Schema {
    g.subschema_for::<T>()
}

fn object(ports: Vec<(&str, Schema, bool)>) -> Value {
    let required: Vec<&str> = ports.iter().filter(|p| !p.2).map(|p| p.0).collect();
    let all: serde_json::Map<String, Value> = ports
        .into_iter()
        .map(|(p, s, _)| (p.to_string(), s.into()))
        .collect();
    json!({"type": "object", "additionalProperties": false, "properties": all, "required": required})
}

/// `inputs`: each with its shape and whether it may be left out.
pub fn openapi(f: &GlueFn, inputs: &[(&str, Shape, bool)], output: Shape) -> Value {
    let settings = SchemaSettings::draft2020_12().with(|s| {
        s.definitions_path = "/components/schemas".into();
        s.meta_schema = None;
    });
    let mut g = SchemaGenerator::new(settings);
    let error = |g: &mut SchemaGenerator, why: &str| json!({"description": why, "content": json_body(g.subschema_for::<GlueError>())});
    let inputs = json_body(object(
        inputs.iter().map(|(p, s, o)| (*p, s(&mut g), *o)).collect(),
    ));
    let output = json_body(object(vec![(f.output.0, output(&mut g), false)]));
    let answers = json!({
        "200": {"description": "The output, by the name of its port", "content": output},
        "413": error(&mut g, "The body is too large; nothing was run"),
        "422": error(&mut g, "A param or an input is not as declared, and nothing was run (`params`, `input`), or the function could not do its work (`failed`). A second try would give the same"),
        "503": {"description": "`busy`: too many calls are here, or this one got no turn; try again"},
    });
    let params: Value = serde_json::from_str(f.params_schema).unwrap_or_default();
    let get = |id: &str, what: &str| {
        let ok = json!({"description": what, "content": json_body(json!({"type": "object"}))});
        json!({"get": {"operationId": id, "responses": {"200": ok}}})
    };
    json!({
        "openapi": "3.1.0",
        "info": {"title": f.name, "version": f.version},
        "paths": {
            "/run": {"post": {
                "operationId": "run",
                "parameters": [{
                    "name": "X-Params",
                    "in": "header",
                    "description": "The params as JSON; none is {}",
                    "content": json_body(params),
                }],
                "requestBody": {"required": true, "content": inputs},
                "responses": answers,
            }},
            "/health": get("health", "The function, its version and its fingerprint"),
            "/openapi.json": get("openapi", "This document"),
        },
        "components": {"schemas": g.take_definitions(true)},
    })
}
