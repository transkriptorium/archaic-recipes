use crate::transform::TransformSet;
use archaic_recipes_core::{Catalogue, PortType, Request, ServiceSig};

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
    // a malformed declaration is the host's bug, found at its first check
    for (name, k) in set.services() {
        let images = k.inputs.values().filter(|t| **t == Image).count();
        let ok = match k.request {
            Request::Image => images == 1 && k.inputs.len() == 1,
            Request::Json => images == 0 && !k.inputs.values().any(|t| *t == Pool),
        };
        assert!(
            ok && !s.contains_key(&name),
            "contract service `{name}`: a name other than layout and pero, and `request: image` takes one image input, `request: json` no image or pool"
        );
        let sig = ServiceSig {
            inputs: k.inputs.clone(),
            outputs: k.outputs.clone(),
        };
        s.insert(name.clone(), sig);
        c.contracts.insert(name, k);
    }
    c.transforms = set.signatures();
    c.model_transforms = c
        .transforms
        .keys()
        .filter(|n| set.is_model(n))
        .cloned()
        .collect();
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
    #[should_panic(expected = "contract service `seg`")]
    fn an_image_request_with_two_inputs_is_refused() {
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
                serde_yaml::from_str("seg: {path: /p, request: image, inputs: {image: image, text: text}, outputs: {}}").unwrap()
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
        super::catalogue(&Two);
    }
}
