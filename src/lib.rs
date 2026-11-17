mod server;

pub mod adapters;
pub mod application;
pub mod domain;

// Re-export application context
pub use server::AppContext;

// Re-export agent runners
pub use adapters::pi_json::PiJsonAgentRunner;
pub use adapters::pi_rpc::PiRpcAgentRunner;
pub use adapters::pi_stdio::PiStdioAgentRunner;
pub use domain::entities::Loom;
pub use domain::value_objects::{AgentAdapter, RigAgentConfig};

// Re-export server lifecycle from composition root
pub use server::{
    init_rig, resolve_shim_rig_dir, AppConfig, build_app_context,
    build_process_strand, run_startup, spawn_process_strand_loop,
    start_config_pipeline, start_event_pipeline, start_knot,
    start_state_writer, step_knot,
};
