//! The process budget is one per process, so its test has a process of its own.
use archaic_recipes_run::Budget;
use std::sync::Arc;

#[test]
fn it_is_set_once_and_before_its_use() {
    Budget::set_process(10 << 20).unwrap();
    assert_eq!(Budget::process().total(), 10 << 20);
    assert!(Arc::ptr_eq(&Budget::process(), &Budget::process()));
    assert!(Budget::set_process(1).is_err());
}
