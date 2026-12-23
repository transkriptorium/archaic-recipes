//! Two functions with one name in one program: a test of its own, because the registry is the program's.
use archaic_glue::GlueError;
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
    let e = archaic_glue::find("same", v).err().unwrap();
    let want = format!("same@{v} is linked twice, from archaic-glue and from archaic-glue");
    assert_eq!(e, want);
    assert_eq!(archaic_glue::check_registry(), Err(want));
}
