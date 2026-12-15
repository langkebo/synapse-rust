//! Binary entry point for the Synapse homeserver daemon.
//!
//! Bootstraps configuration and telemetry, builds the server, and runs the
//! client and federation listeners until shutdown.

use synapse_rust::common::config::Config;

// jemalloc 全局分配器（profiling feature）：配合 MALLOC_CONF 定位内存泄漏/OOM。
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::panic::set_hook(Box::new(|panic_info| {
        // panic hook 在 init_logging 之前就会跑，tracing subscriber 可能尚未初始化，
        // 用 eprintln! 是合理兜底。init_logging 之后 tracing 接管 stdout/stderr 重定向。
        let location = panic_info
            .location()
            .map_or_else(|| "unknown".to_string(), |l| format!("{}:{}:{}", l.file(), l.line(), l.column()));
        let message = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            s.to_string()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "Unknown panic".to_string()
        };
        eprintln!("PANIC at {location}: {message}");
        // INF-11：backtrace 只在运维显式打开 `RUST_BACKTRACE`（非空且非 "0"）时打印。
        // 默认只保留位置与消息，避免把内部路径/调用栈无条件刷进生产日志。
        let backtrace_enabled = std::env::var("RUST_BACKTRACE").is_ok_and(|value| !value.is_empty() && value != "0");
        if backtrace_enabled {
            eprintln!("Backtrace: {:?}", std::backtrace::Backtrace::capture());
        }
    }));

    // 0. Offline checks that must not depend on a running server. `--validate-topology`
    //    answers with an exit code so a bad worker block can fail a deployment
    //    instead of being logged and ignored at startup (W-B). Placed before
    //    `Config::load` only in appearance: the check loads the configuration
    //    itself, and exits the process rather than returning, so the normal
    //    startup path below is untouched when the flag is absent.
    if synapse_rust::cli::wants_topology_validation(std::env::args()) {
        std::process::exit(synapse_rust::cli::run_offline_topology_check());
    }

    // 1. Load configuration
    //    Config 加载发生在 init_telemetry 之前；tracing subscriber 尚未 setup，
    //    所以保留 eprintln! 作为用户可见的启动错误兜底。
    let config = match Config::load() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("Failed to load configuration: {e}");
            std::process::exit(1);
        }
    };

    // 2. Initialize telemetry and global tracing/logging.
    //    The returned guard flushes telemetry on drop.
    let _telemetry_guard = synapse_rust::server::telemetry::init_telemetry(&config);

    // 审计 #12：此时 tracing subscriber 已就绪，输出环境变量覆盖告警。
    config.log_env_overrides();

    tracing::info!("Starting Synapse Rust Matrix Server...");
    tracing::info!("Server name: {}", config.server.name);
    tracing::info!("Listening on: {}:{}", config.server.host, config.server.port);

    let server = synapse_rust::SynapseServer::new(config).await?;

    server.run().await?;

    // Graceful shutdown — telemetry is flushed when _telemetry_guard is dropped.
    Ok(())
}
