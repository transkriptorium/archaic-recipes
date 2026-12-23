use archaic_glue::{GlueError, find, registry};
use archaic_ports::{Lines, Table};
use serde_json::{Value, json};

archaic_glue::import_types!(schema = "tests/fixtures/scale.params.schema.json");

/// Every probability times `factor`.
#[archaic_glue::function(
    name = "scale",
    output = "page",
    schema = "tests/fixtures/scale.params.schema.json"
)]
fn scale(mut page: Lines, params: &Params) -> Result<Lines, GlueError> {
    let words = page.lines.iter_mut().flat_map(|l| &mut l.words);
    for r in words.flat_map(|w| &mut w.readings) {
        r.wc *= params.factor;
    }
    Ok(page)
}

/// Two inputs of which it gives one, and what it does when `factor` is 0 or 1.
#[archaic_glue::function(name = "echo_all", schema = "tests/fixtures/scale.params.schema.json")]
pub fn echo(tables: Vec<Table>, extra: Value, params: &Params) -> Result<Value, GlueError> {
    if params.factor == 0.0 {
        return Err(GlueError::failed("nothing to do"));
    }
    assert!(params.factor < 1.0, "one is too much");
    Ok(json!({"n": tables.len(), "extra": extra}))
}

const VERSION: &str = env!("CARGO_PKG_VERSION");

fn page(wc: f64) -> Value {
    json!({"page": {"lines": [{"id": "l1", "words": [{"readings": [{"slot": 0, "text": "a", "wc": wc}]}]}]}})
}

fn call(name: &str, inputs: Value, params: &str) -> Result<Value, GlueError> {
    let f = find(name, VERSION).unwrap();
    let out = (f.call_json)(inputs.to_string().as_bytes(), params.as_bytes())?;
    Ok(serde_json::from_slice(&out).unwrap())
}

#[test]
fn expands_to_a_registered_entry() {
    let f = find("scale", VERSION).unwrap();
    assert_eq!(
        (f.name, f.version, f.krate),
        ("scale", VERSION, "archaic-glue")
    );
    assert_eq!(
        (f.inputs, f.output),
        (&[("page", "pool")][..], ("page", "pool"))
    );
    assert!(std::ptr::eq(f, <Scale as archaic_glue::Function>::ENTRY));
    assert!(find("scale", "9.9.9").is_none() && find("nope", VERSION).is_none());
    let e = find("echo_all", VERSION).unwrap();
    assert_eq!(e.inputs, [("tables", "json"), ("extra", "json")]);
    assert_eq!(e.output, ("out", "json"));
}

#[test]
fn two_functions_in_one_binary_both_register() {
    let mut names: Vec<_> = registry().iter().map(|f| f.name).collect();
    names.sort();
    assert_eq!(names, ["echo_all", "scale"]);
}

#[test]
fn call_json_runs_the_function() {
    let out = call("scale", page(0.8), r#"{"factor": 0.5}"#).unwrap();
    assert_eq!(
        out["page"]["lines"][0]["words"][0]["readings"][0]["wc"],
        0.4
    );
    let out = call(
        "echo_all",
        json!({"tables": [], "extra": [1]}),
        r#"{"factor": 0.5}"#,
    );
    assert_eq!(out.unwrap(), json!({"out": {"n": 0, "extra": [1]}}));
}

#[test]
fn params_out_of_range_name_the_field() {
    let e = call("scale", page(0.8), r#"{"factor": 2}"#).unwrap_err();
    assert!(
        matches!(&e, GlueError::Params { field, .. } if field == "/factor"),
        "{e:?}"
    );
    assert_eq!(e.status(), 422);
    assert!(e.to_string().starts_with("params /factor: "), "{e}");
}

#[test]
fn unknown_missing_and_unreadable_params_are_refused() {
    for bad in [r#"{"factor": 0.5, "x": 1}"#, "", "{}", "null", "{"] {
        let e = call("scale", page(0.8), bad).unwrap_err();
        assert!(
            matches!(&e, GlueError::Params { field, .. } if field == "/"),
            "{bad}: {e:?}"
        );
    }
}

#[test]
fn bad_input_names_the_path() {
    let field = |v: Value| match call("scale", v, r#"{"factor": 1}"#).unwrap_err() {
        e @ GlueError::Input { .. } => {
            assert_eq!(e.status(), 422);
            let GlueError::Input { field, .. } = e else {
                unreachable!()
            };
            field
        }
        e => panic!("{e:?}"),
    };
    let mut p = page(0.8);
    p["page"]["lines"][0]["id"] = json!(3);
    assert_eq!(field(p), "/page/lines/0/id");
    assert_eq!(field(json!({})), "/");
    // a port the function has not is a mistake of who calls, never dropped in silence
    let mut p = page(0.8);
    p["pages"] = json!([]);
    assert_eq!(field(p), "/pages");
}

#[test]
fn a_function_that_fails_or_panics_gives_an_error() {
    let ins = || json!({"tables": [], "extra": null});
    let e = call("echo_all", ins(), r#"{"factor": 0}"#).unwrap_err();
    assert_eq!(
        (e.status(), e.to_string().as_str()),
        (500, "failed: nothing to do")
    );
    let e = call("echo_all", ins(), r#"{"factor": 1}"#).unwrap_err();
    assert_eq!(
        e.to_string(),
        "failed: the function panicked: one is too much"
    );
}

#[test]
fn openapi_keeps_param_bounds() {
    let v = (find("scale", VERSION).unwrap().openapi)();
    assert_eq!(v["openapi"], "3.1.0");
    for p in ["/run", "/health", "/openapi.json"] {
        assert!(v["paths"].get(p).is_some(), "{p}");
    }
    let run = &v["paths"]["/run"]["post"];
    let p = &run["parameters"][0];
    assert_eq!(p["name"], "X-Params");
    let props = &p["content"]["application/json"]["schema"]["properties"];
    assert_eq!(props["factor"]["maximum"], 1);
    assert_eq!(props["seed"]["minimum"], 0);
    let error = "/components/schemas/GlueError";
    let schema = &run["responses"]["422"]["content"]["application/json"]["schema"];
    assert_eq!(schema["$ref"], format!("#{error}"));
    assert!(v.pointer(error).is_some());
    // every reference leads somewhere
    let text = v.to_string();
    let refs: Vec<_> = text.split(r##""$ref":"#"##).skip(1).collect();
    assert!(refs.len() > 3);
    for r in refs {
        let at = r.split('"').next().unwrap();
        assert!(v.pointer(at).is_some(), "{at}");
    }
}

#[test]
#[cfg(feature = "build")]
fn fingerprint_is_stable_and_ignores_target() {
    let dir = tempfile::tempdir().unwrap();
    let put = |p: &str, text: &str| {
        let p = dir.path().join(p);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    let now = || archaic_glue::fingerprint(dir.path()).unwrap();
    put("Cargo.toml", "[package]");
    put("params.schema.json", "{}");
    put("src/lib.rs", "fn a() {}");
    let first = now();
    assert!(first.starts_with("sha256:") && first.len() == 71, "{first}");
    put("target/debug/x.rs", "x");
    put("README.md", "x");
    assert_eq!(now(), first);
    put("src/sub/b.rs", "");
    let second = now();
    assert_ne!(second, first);
    put("src/lib.rs", "fn b() {}");
    assert_ne!(now(), second);
    std::fs::remove_file(dir.path().join("params.schema.json")).unwrap();
    assert!(archaic_glue::fingerprint(dir.path()).is_err());
}
