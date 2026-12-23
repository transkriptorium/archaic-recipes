use archaic_glue::{Function, GlueError, GlueFn, Registry};
use archaic_ports::{ImageRef, Lines, Table};
use serde_json::{Value, json};

archaic_glue::params!();

/// Every probability times `factor`.
#[archaic_glue::function(name = "scale", output = "page")]
fn scale(mut page: Lines, params: &Params) -> Result<Lines, GlueError> {
    let words = page.lines.iter_mut().flat_map(|l| &mut l.words);
    for r in words.flat_map(|w| &mut w.readings) {
        r.wc *= params.factor;
    }
    Ok(page)
}

/// Names that mean something else here or in the code around a function.
mod awkward {
    use super::*;
    #[archaic_glue::function(name = "lines", output = "type")]
    fn call(r#type: Lines, params: &Params) -> Result<Lines, GlueError> {
        assert_eq!((params.r#type, params.seed), (false, None));
        Ok(r#type)
    }
    #[archaic_glue::function(name = "result", output = "self")]
    fn params(params: Value, p: &Params) -> Result<Value, GlueError> {
        Ok(json!([params, p.mode, p.r#type, p.seed]))
    }
}

/// What a function sees of a value, as text.
#[archaic_glue::function(name = "text_of")]
fn text_of(v: Value, _: &Params) -> Result<Value, GlueError> {
    Ok(v.to_string().into())
}

/// An input that need not be there.
#[archaic_glue::function(name = "looks")]
fn looks(image: Option<ImageRef>, _: &Params) -> Result<Value, GlueError> {
    Ok(json!(
        image.map(|i| (i.uri.clone(), i.bytes().ok().map(<[u8]>::len)))
    ))
}

/// Two inputs of which it gives one, and what it does when `factor` is 0 or 1.
#[archaic_glue::function(name = "echo_all")]
pub fn echo(tables: Vec<Table>, extra: Value, params: &Params) -> Result<Value, GlueError> {
    if params.factor == 0.0 {
        return Err(GlueError::failed("nothing to do"));
    }
    assert!(params.factor < 1.0, "one is too much");
    Ok(json!({"n": tables.len(), "extra": extra}))
}

fn registry() -> Registry {
    let all = [
        ScaleFunction::ENTRY,
        EchoAllFunction::ENTRY,
        awkward::LinesFunction::ENTRY,
        awkward::ResultFunction::ENTRY,
        TextOfFunction::ENTRY,
        LooksFunction::ENTRY,
    ];
    Registry::new(&all).unwrap()
}

fn ports(f: &GlueFn) -> Vec<(&'static str, &'static str)> {
    f.inputs.iter().map(|i| (i.name, i.kind)).collect()
}

fn find(name: &str, version: &str) -> Option<&'static GlueFn> {
    registry().find(name, version)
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
        (ports(f), f.output),
        (vec![("page", "pool")], ("page", "pool"))
    );
    assert!(std::ptr::eq(
        f,
        <ScaleFunction as archaic_glue::Function>::ENTRY
    ));
    assert!(find("scale", "9.9.9").is_none());
    let e = find("echo_all", VERSION).unwrap();
    assert_eq!(ports(e), [("tables", "json"), ("extra", "json")]);
    assert_eq!(e.output, ("out", "json"));
}

#[test]
fn a_host_has_the_functions_it_lists() {
    let mut names: Vec<_> = registry().all().iter().map(|f| f.name).collect();
    names.sort();
    assert_eq!(
        names,
        ["echo_all", "lines", "looks", "result", "scale", "text_of"]
    );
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
fn a_param_that_is_not_as_declared_is_named() {
    let is = |params: &str, at: &str, why: &str| {
        let e = call("scale", page(0.8), params).unwrap_err();
        let GlueError::Params { field, message } = &e else {
            panic!("{e:?}");
        };
        assert!(field == at && message.contains(why), "{params}: {e}");
    };
    is(r#"{"factor": 0.5, "x": 1}"#, "/", "no param `x`");
    for none in ["", "{}"] {
        is(none, "/", "`factor` is missing");
    }
    is("null", "/", "not an object");
    is("{", "/", "EOF");
    is(
        r#"{"factor": -0.1}"#,
        "/factor",
        "-0.1 is below the minimum of 0",
    );
    is(r#"{"factor": "1"}"#, "/factor", "not a number");
    is(r#"{"factor": null}"#, "/factor", "not a number");
    is(
        r#"{"factor": 1, "seed": 0.5}"#,
        "/seed",
        "not a whole number",
    );
    is(
        r#"{"factor": 1, "seed": 9223372036854775808}"#,
        "/seed",
        "at most 64 bits",
    );
    is(r#"{"factor": 1, "seed": 1e30}"#, "/seed", "at most 64 bits");
    is(
        r#"{"factor": 1, "mode": "soft"}"#,
        "/mode",
        "\"soft\" is not one of plain, loud",
    );
    is(r#"{"factor": 1, "type": 0}"#, "/type", "not true or false");
}

#[test]
fn defaults_and_awkward_names_work() {
    let out = call(
        "result",
        json!({"params": 1}),
        r#"{"factor": 1, "seed": 7}"#,
    );
    assert_eq!(out.unwrap(), json!({"self": [1, "plain", false, 7]}));
    let lines = json!({"lines": [], "tomorrow": 1});
    let out = call("lines", json!({"type": lines}), r#"{"factor": 1}"#);
    assert_eq!(out.unwrap(), json!({"type": lines}));
}

/// The published schema calls 7.0 a whole number.
#[test]
fn a_whole_number_may_be_written_as_a_float() {
    for seed in ["7", "7.0", "7e0"] {
        let out = call(
            "result",
            json!({"params": 1}),
            &format!("{{\"factor\": 1, \"seed\": {seed}}}"),
        );
        assert_eq!(out.unwrap()["self"][3], 7);
    }
}

#[test]
fn an_optional_input_may_be_missing() {
    let f = find("looks", VERSION).unwrap();
    assert_eq!(ports(f), [("image", "image")]);
    let uri = "https://store.example/a.jpg";
    for (ins, out) in [
        (json!({}), json!(null)),
        (json!({"image": null}), json!(null)),
        (json!({"image": {"uri": uri}}), json!([uri, null])),
    ] {
        assert_eq!(call("looks", ins, r#"{"factor": 1}"#).unwrap()["out"], out);
    }
    let fetched = [(uri.to_string(), [1, 2, 3][..].into())].into();
    let ins = json!({"image": {"uri": uri}});
    let out = archaic_ports::with_images(fetched, || call("looks", ins, r#"{"factor": 1}"#));
    assert_eq!(out.unwrap()["out"], json!([uri, 3]));
}

#[test]
fn numbers_go_through_exactly_or_not_at_all() {
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let floats = std::iter::repeat_with(move || {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        f64::from_bits(x)
    });
    let floats: Vec<f64> = floats.filter(|f| f.is_finite()).take(100_000).collect();
    let ins = json!({"tables": [], "extra": floats});
    let out = call("echo_all", ins, r#"{"factor": 0.5}"#).unwrap();
    let back = out["out"]["extra"].as_array().unwrap();
    let same = |(a, b): (&f64, &Value)| b.as_f64().is_some_and(|b| b.to_bits() == a.to_bits());
    assert_eq!(floats.iter().zip(back).filter(|p| !same(*p)).count(), 0);

    let f = find("echo_all", VERSION).unwrap();
    let ins = br#"{"tables": [], "extra": 18446744073709551616}"#;
    let e = (f.call_json)(ins, br#"{"factor": 0.5}"#).unwrap_err();
    assert!(
        e.to_string()
            .contains("18446744073709551616 is a whole number"),
        "{e}"
    );
    let e = call("scale", page(1.5), r#"{"factor": 0.5}"#).unwrap_err();
    assert!(e.to_string().contains("wc is 1.5"), "{e}");
}

/// Two programs may keep the order of keys differently; the bytes may not. It can only fail with `--features serde_json/preserve_order`, which is not on
/// here because it would change the engine's own tests.
#[test]
fn the_output_has_its_keys_in_order() {
    let f = find("echo_all", VERSION).unwrap();
    let ins = br#"{"tables": [], "extra": [{"z": 1, "a": {"y": 1, "b": 2}}]}"#;
    let out = (f.call_json)(ins, br#"{"factor": 0.5}"#).unwrap();
    let want = r#"{"out":{"extra":[{"a":{"b":2,"y":1},"z":1}],"n":0}}"#;
    assert_eq!(String::from_utf8(out).unwrap(), want);
    // and the function sees them in order
    let f = find("text_of", VERSION).unwrap();
    let out = (f.call_json)(
        br#"{"v": {"z": 1, "a": {"y": 1, "b": 1.50}}}"#,
        br#"{"factor": 1}"#,
    );
    let want = r#"{"out":"{\"a\":{\"b\":1.5,\"y\":1},\"z\":1}"}"#;
    assert_eq!(String::from_utf8(out.unwrap()).unwrap(), want);
}

/// The text of a panic can quote a page: whoever asked gets it, the log of the program does not.
#[test]
fn a_panic_is_not_quoted_in_the_log() {
    if std::env::var_os("GLUE_PANICS").is_some() {
        let e = call(
            "echo_all",
            json!({"tables": [], "extra": null}),
            r#"{"factor": 1}"#,
        );
        assert!(e.unwrap_err().to_string().contains("one is too much"));
        // the host's own panics are told as ever
        assert!(std::panic::catch_unwind(|| panic!("the host's words")).is_err());
        return;
    }
    let me = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "a_panic_is_not_quoted_in_the_log", "--nocapture"])
        .env("GLUE_PANICS", "1")
        .output()
        .unwrap();
    let log = String::from_utf8(me.stderr).unwrap();
    assert!(
        me.status.success() && log.contains("a glue function panicked at "),
        "{log}"
    );
    assert!(!log.contains("one is too much"), "{log}");
    assert!(log.contains("the host's words"), "{log}");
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
    assert_eq!(field(json!({})), "/page");
    // a port the function has not is a mistake of who calls, never dropped in silence
    let mut p = page(0.8);
    p["pages"] = json!([]);
    assert_eq!(field(p), "/pages");
    let f = find("scale", VERSION).unwrap();
    let e = (f.call_json)(
        br#"{"page": {"lines": []}, "page": {"lines": []}}"#,
        br#"{"factor": 1}"#,
    );
    assert!(e.unwrap_err().to_string().contains("`page` is there twice"));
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
fn openapi_keeps_what_the_params_say() {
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
    assert_eq!(props["seed"]["x-es"]["title"], "Semilla");
    let error = "/components/schemas/GlueError";
    let schema = &run["responses"]["422"]["content"]["application/json"]["schema"];
    assert_eq!(schema["$ref"], format!("#{error}"));
    assert!(v.pointer(error).is_some());
    // every reference leads somewhere
    let text = v.to_string();
    let refs: Vec<_> = text.split(r##""$ref":"#"##).skip(1).collect();
    assert!(refs.len() > 2);
    for r in refs {
        let at = r.split('"').next().unwrap();
        assert!(v.pointer(at).is_some(), "{at}");
    }
}

/// Whoever checks a recipe must know which inputs it may leave out.
#[test]
fn an_option_is_an_input_that_need_not_be_there() {
    let looks = find("looks", VERSION).unwrap();
    assert!(looks.inputs[0].optional);
    assert_eq!(looks.signature()["optional"], json!(["image"]));
    let scale = find("scale", VERSION).unwrap();
    assert!(!scale.inputs[0].optional && scale.signature().get("optional").is_none());
}
