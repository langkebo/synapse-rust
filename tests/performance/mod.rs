pub mod api_load_tests;
pub mod appservice_scheduler_perf_tests;
pub mod manual_smoke_tests;
pub mod query_performance_tests;

/// Fail closed when a performance fixture could not be built.
///
/// `cargo test` records a plain `return` as `ok`, so `eprintln!("Skipping …") + return`
/// turns a missing database into a green run. Same contract as
/// `tests/integration/mod.rs::skip_or_fail_without_db`: a test that cannot run must fail.
pub(crate) fn fail_closed(reason: &str) -> ! {
    panic!("refusing to skip-as-pass: {reason}");
}
