//! What a function takes and gives, as OpenAPI 3.1. For people and for the website; no client is generated from it.
use crate::{GlueError, GlueFn};
use schemars::generate::SchemaSettings;
use schemars::{JsonSchema, SchemaGenerator};
use serde_json::{Value, json};

fn json_body(schema: impl Into<Value>) -> Value {
    json!({"application/json": {"schema": schema.into()}})
}

pub fn openapi<I: JsonSchema, O: JsonSchema>(f: &GlueFn) -> Value {
    let settings = SchemaSettings::draft2020_12().with(|s| {
        s.definitions_path = "/components/schemas".into();
        s.meta_schema = None;
    });
    let mut g = SchemaGenerator::new(settings);
    let error = |g: &mut SchemaGenerator, why: &str| json!({"description": why, "content": json_body(g.subschema_for::<GlueError>())});
    let inputs = json_body(g.subschema_for::<I>());
    let output = json_body(g.subschema_for::<O>());
    let answers = json!({
        "200": {"description": "The output, by the name of its port", "content": output},
        "413": error(&mut g, "The body is too large; nothing was run"),
        "422": error(&mut g, "A param or an input is not as declared; nothing was run"),
        "500": error(&mut g, "The function failed"),
    });
    let mut params: Value = serde_json::from_str(f.params_schema).unwrap_or_default();
    if let Some(m) = params.as_object_mut() {
        // its own document, so that its references stay inside it
        let id = "params.schema.json".into();
        m.entry("$id").or_insert(id);
    }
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
