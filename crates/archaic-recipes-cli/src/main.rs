fn main() -> std::process::ExitCode {
    archaic_recipes_cli::main_with(std::sync::Arc::new(archaic_recipes_run::NoTransforms))
}
