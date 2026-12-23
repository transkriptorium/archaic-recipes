//! Two functions with one name in one program.
use archaic_glue::{Function, GlueError, Registry};
use serde_json::Value;

archaic_glue::params!();

mod a {
    #[archaic_glue::function(name = "same")]
    pub fn first(x: super::Value, _: &super::Params) -> Result<super::Value, super::GlueError> {
        Ok(x)
    }
}

mod b {
    #[archaic_glue::function(name = "same")]
    pub fn second(x: super::Value, _: &super::Params) -> Result<super::Value, super::GlueError> {
        Ok(x)
    }
}

#[test]
fn a_name_that_is_linked_twice_is_refused() {
    let v = env!("CARGO_PKG_VERSION");
    let both = [a::SameFunction::ENTRY, b::SameFunction::ENTRY];
    let want = format!("same@{v} is linked twice, from archaic-glue and from archaic-glue");
    assert_eq!(Registry::new(&both).err(), Some(want));
    assert!(Registry::new(&both[..1]).is_ok());
}
