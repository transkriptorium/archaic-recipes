use crate::transform::TransformSet;
use archaic_recipes_core::{Catalogue, PortType, ServiceSig};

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
    c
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
        assert_eq!(c.options.keys().collect::<Vec<_>>(), ["tiles"]);
        // a set that says nothing of them has neither, and refuses to make items
        let c = super::catalogue(&crate::transform::NoTransforms);
        assert!(c.many.is_empty() && c.options.is_empty());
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
