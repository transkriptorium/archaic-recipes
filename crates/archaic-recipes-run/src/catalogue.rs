use crate::transform::TransformSet;
use archaic_recipes_core::{Catalogue, PortType, ServiceSig};

fn sig(i: &[(&str, PortType)], o: &[(&str, PortType)]) -> ServiceSig {
    let m = |p: &[(&str, PortType)]| p.iter().map(|(n, t)| (n.to_string(), *t)).collect();
    ServiceSig {
        inputs: m(i),
        outputs: m(o),
    }
}

/// What a recipe may name: the services (`layout`, `pero`), the public `pero.to_doc`, `pero.lm` and `lines.policy`, and the transforms of the set, with their port types. `check` and `run` type-check against it.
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
}
