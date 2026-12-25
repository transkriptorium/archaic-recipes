use crate::transform::TransformSet;
use archaic_recipes_core::{Catalogue, PortType, ServiceSig};
use serde_json::json;

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
    }
}

/// What a recipe may name: the services (`layout`, `pero` and the set's contracts), the public `pero.to_doc`, `pero.lm` and `lines.policy`, and the transforms of the set, with their port types. `check` and `run` type-check against it.
pub fn catalogue(set: &dyn TransformSet) -> Catalogue {
    use PortType::{Doc, Image, Layout, PeroResult, Pool};
    let mut c = Catalogue::default();
    let s = &mut c.services;
    s.insert(
        "layout".into(),
        sig(&[("image", Image)], &[("regions", Layout)]),
    );
    s.insert(
        "pero".into(),
        sig(&[("image", Image)], &[("pero", PeroResult)]),
    );
    // a malformed declaration is the host's bug: `check` names it (`CheckError::BadContract`), and a clash never replaces layout or pero
    for (name, k) in set.services() {
        if !s.contains_key(&name) {
            let sig = ServiceSig {
                inputs: k.inputs.clone(),
                outputs: k.outputs.clone(),
            };
            s.insert(name.clone(), sig);
        }
        c.contracts.insert(name, k);
    }
    c.transforms = set.signatures();
    c.model_transforms = c
        .transforms
        .keys()
        .filter(|n| set.is_model(n))
        .cloned()
        .collect();
    for n in c.transforms.keys() {
        let many = set.many(n);
        if !many.is_empty() {
            c.many.insert(n.clone(), many);
        }
        let optional = set.optional(n);
        if !optional.is_empty() {
            c.optional.insert(n.clone(), optional);
        }
        if let Some(schema) = set.options(n) {
            c.options.insert(n.clone(), schema);
        }
    }
    c.transforms.insert(
        "pero.to_doc".into(),
        sig(&[("pero", PeroResult)], &[("alto", Doc)]),
    );
    c.transforms.insert(
        "pero.lm".into(),
        sig(&[("pero", PeroResult)], &[("pero", PeroResult)]),
    );
    c.transforms.insert(
        "lines.policy".into(),
        sig(&[("page", Pool)], &[("page", Pool)]),
    );
    for n in ["pero.to_doc", "pero.lm", "lines.policy"] {
        c.options.insert(n.into(), public_options(n));
    }
    c
}

/// The options of the engine's own transforms, in the form every set gives them: JSON Schema, with the words in Spanish under `x-es`,
/// what a number counts under `x-unit`, a word for each value of an `enum` under `x-values`, and
/// for the whole under `x-for` what the step is for.
fn public_options(name: &str) -> serde_json::Value {
    let (words, properties, required) = match name {
        "pero.lm" => (
            json!({
                "title": "Choose likely letters",
                "x-for": "reading",
                "description": "Works out the text of each line again with a model that knows which letters tend to follow one another.",
                "x-es": {"title": "Elegir letras probables", "description": "Vuelve a calcular el texto de cada línea con un modelo que sabe qué letras suelen ir seguidas."}
            }),
            json!({
                "name": {
                    "type": "string",
                    "pattern": "^[A-Za-z0-9_-][A-Za-z0-9._-]*$",
                    "title": "Letter model",
                    "description": "The name of the model's file in the folder of the letter models, without its ending.",
                    "x-es": {"title": "Modelo de letras", "description": "El nombre del archivo del modelo en la carpeta de los modelos de letras, sin su extensión."}
                },
                "map": {
                    "type": "object",
                    "additionalProperties": {"type": "string"},
                    "default": {},
                    "title": "Characters written otherwise",
                    "description": "For a model written with other characters: each character of the reader, and what the model has in its place.",
                    "x-es": {"title": "Caracteres escritos de otra forma", "description": "Para un modelo escrito con otros caracteres: cada carácter del lector y el que el modelo tiene en su lugar."}
                },
                "neutral": {
                    "type": "array",
                    "items": {"type": "string"},
                    "default": [],
                    "title": "Characters the model may lack",
                    "description": "Characters that stay possible although the model does not know them.",
                    "x-es": {"title": "Caracteres que pueden faltar en el modelo", "description": "Caracteres que siguen siendo posibles aunque el modelo no los conozca."}
                }
            }),
            json!(["name"]),
        ),
        "lines.policy" => (
            json!({
                "title": "Pick lines to read again",
                "x-for": "reading",
                "description": "Picks the lines that a later step reads again: all of them, or only those read with little certainty.",
                "x-es": {"title": "Elegir líneas para releer", "description": "Elige las líneas que un paso posterior lee de nuevo: todas, o solo las leídas con poca certeza."}
            }),
            json!({
                "name": {
                    "type": "string",
                    "title": "Name of the choice",
                    "description": "What the lines picked here are called; a later step names it in `select`.",
                    "x-es": {"title": "Nombre de la selección", "description": "Cómo se llaman las líneas elegidas aquí; un paso posterior lo pone en `select`."}
                },
                "mode": {
                    "type": "string",
                    "enum": ["on", "off", "below"],
                    "x-values": {"on": "all", "off": "none", "below": "below a limit"},
                    "title": "Which lines",
                    "description": "`on`: all of them. `off`: none. `below`: those read with less certainty than the limit, and those without one.",
                    "x-es": {"title": "Qué líneas", "x-values": {"on": "todas", "off": "ninguna", "below": "por debajo de un límite"}, "description": "`on`: todas. `off`: ninguna. `below`: las leídas con menos certeza que el límite y las que no tienen ninguna."}
                },
                "below": {
                    "type": "number",
                    "minimum": 0,
                    "maximum": 1,
                    "x-unit": "of 1",
                    "title": "Limit of certainty",
                    "description": "Only for `below`, which needs it.",
                    "x-es": {"title": "Límite de certeza", "x-unit": "de 1", "description": "Solo para `below`, que lo necesita."}
                }
            }),
            json!(["name", "mode"]),
        ),
        _ => (
            json!({
                "title": "Open the reader's answer",
                "x-for": "reading",
                "description": "Takes the page out of the OCR reader's answer, so that the other steps can work on it.",
                "x-es": {"title": "Abrir la respuesta del lector", "description": "Saca la página de la respuesta del lector OCR, para que los demás pasos puedan trabajar con ella."}
            }),
            json!({}),
            json!([]),
        ),
    };
    let mut schema = words;
    schema["type"] = json!("object");
    schema["additionalProperties"] = json!(false);
    schema["properties"] = properties;
    schema["required"] = required;
    schema
}

#[cfg(test)]
mod tests {
    #[test]
    fn names_the_services_and_the_public_transform() {
        let c = super::catalogue(&crate::transform::NoTransforms);
        assert!(c.services.contains_key("layout") && c.services.contains_key("pero"));
        assert_eq!(c.transforms.len(), 3);
        assert!(c.transforms["pero.to_doc"].outputs.contains_key("alto"));
    }

    #[test]
    fn the_public_transforms_say_what_they_do_in_two_languages() {
        let c = super::catalogue(&crate::transform::NoTransforms);
        assert_eq!(c.options.len(), 3);
        for (name, schema) in &c.options {
            assert_eq!(schema["x-for"], "reading", "{name}");
            let props = schema["properties"].as_object().unwrap();
            for x in std::iter::once(schema).chain(props.values()) {
                for words in [x, &x["x-es"]] {
                    assert!(words["title"].is_string(), "{name}");
                    assert!(words["description"].is_string(), "{name}");
                    assert_eq!(words["x-unit"].is_string(), x["type"] == "number", "{name}");
                    for v in x["enum"].as_array().into_iter().flatten() {
                        assert!(words["x-values"][v.as_str().unwrap()].is_string(), "{name}");
                    }
                }
            }
        }
    }

    /// What the three take is written twice, here and where they read it: both say the same.
    #[test]
    fn the_public_transforms_declare_what_they_take() {
        let c = super::catalogue(&crate::transform::NoTransforms);
        let fits = |name: &str, params: serde_json::Value| {
            let r = archaic_recipes_core::Recipe::from_yaml(&format!(
                "name: t\nversion: 1\nmeter: page\nnodes: [{{id: a, name: {name}, params: {params}}}]\n"
            ));
            let errs = archaic_recipes_core::check(&r.unwrap(), &c).unwrap_err();
            let bad = |e: &archaic_recipes_core::CheckError| {
                matches!(e, archaic_recipes_core::CheckError::BadParams { .. })
            };
            !errs.iter().any(bad)
        };
        use serde_json::json;
        for (name, params, good) in [
            ("pero.to_doc", json!({}), true),
            ("pero.to_doc", json!({"x": 1}), false),
            ("lines.policy", json!({"name": "a", "mode": "on"}), true),
            (
                "lines.policy",
                json!({"name": "a", "mode": "below", "below": 0.5}),
                true,
            ),
            (
                "lines.policy",
                json!({"name": "a", "mode": "below", "below": 1.5}),
                false,
            ),
            ("lines.policy", json!({"mode": "on"}), false),
            ("lines.policy", json!({"name": "a", "mode": "some"}), false),
            (
                "pero.lm",
                json!({"name": "es-1900", "map": {"a": "b"}, "neutral": ["~"]}),
                true,
            ),
            ("pero.lm", json!({"name": "../x"}), false),
            ("pero.lm", json!({"name": "a", "map": {"a": 1}}), false),
            ("pero.lm", json!({}), false),
        ] {
            assert_eq!(fits(name, params.clone()), good, "{name} {params}");
        }
    }

    #[test]
    fn many_ports_and_options_come_from_the_set() {
        use crate::transform::{Applied, Deps, Ports, TransformSet};
        use archaic_recipes_core::PortType::{Image, Text};
        struct Tiles;
        impl TransformSet for Tiles {
            fn signatures(
                &self,
            ) -> std::collections::BTreeMap<String, archaic_recipes_core::TransformSig>
            {
                [
                    (
                        "tiles".into(),
                        super::sig(&[("image", Image)], &[("tiles", Image)]),
                    ),
                    (
                        "plain".into(),
                        super::sig(&[("text", Text)], &[("text", Text)]),
                    ),
                ]
                .into()
            }
            fn many(&self, name: &str) -> std::collections::BTreeSet<String> {
                (name == "tiles")
                    .then(|| "tiles".to_string())
                    .into_iter()
                    .collect()
            }
            fn options(&self, name: &str) -> Option<serde_json::Value> {
                (name == "tiles").then(|| serde_json::json!({"type": "object"}))
            }
            fn apply(
                &self,
                _: &str,
                _: &Ports,
                _: &serde_json::Value,
                _: &Deps,
                _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
            ) -> Result<Applied, String> {
                unreachable!()
            }
        }
        let c = super::catalogue(&Tiles);
        assert_eq!(
            c.many,
            [("tiles".to_string(), ["tiles".to_string()].into())].into()
        );
        assert!(c.options.contains_key("tiles") && !c.options.contains_key("plain"));
        // a set that says nothing of them has neither, and refuses to make items
        let c = super::catalogue(&crate::transform::NoTransforms);
        assert!(c.many.is_empty() && !c.options.contains_key("tiles"));
        let e = Tiles.needs("plain", &Ports::new(), &serde_json::Value::Null);
        assert!(e.unwrap_err().contains("`plain`"));
    }

    #[test]
    fn a_malformed_contract_is_a_check_error_naming_the_service_and_the_field() {
        struct Two;
        impl crate::transform::TransformSet for Two {
            fn signatures(
                &self,
            ) -> std::collections::BTreeMap<String, archaic_recipes_core::TransformSig>
            {
                Default::default()
            }
            fn services(
                &self,
            ) -> std::collections::BTreeMap<String, archaic_recipes_core::Contract> {
                serde_yaml::from_str("seg: {path: /p, request: image, inputs: {image: image, text: text}, outputs: {}}\npero: {path: /p, request: json, inputs: {}, outputs: {}}").unwrap()
            }
            fn apply(
                &self,
                _: &str,
                _: &crate::transform::Ports,
                _: &serde_json::Value,
                _: &crate::transform::Deps,
                _: Option<&dyn archaic_recipes_core::chat::ChatClient>,
            ) -> Result<crate::transform::Applied, String> {
                unreachable!()
            }
        }
        let c = super::catalogue(&Two);
        // the engine's own `pero` is kept
        assert!(c.services["pero"].outputs.contains_key("pero"));
        let r = archaic_recipes_core::Recipe::from_yaml(
            "name: t\nversion: 1\nmeter: page\nnodes: []\n",
        )
        .unwrap();
        let errs = archaic_recipes_core::check(&r, &c).unwrap_err();
        let bad: Vec<_> = errs
            .iter()
            .filter_map(|e| match e {
                archaic_recipes_core::CheckError::BadContract { service, field, .. } => {
                    Some((service.as_str(), *field))
                }
                _ => None,
            })
            .collect();
        assert_eq!(bad, [("pero", "name"), ("seg", "inputs")], "{errs:?}");
    }
}
