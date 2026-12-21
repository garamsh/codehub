//! `job-agent`: runs the one job its environment names (ADR 0096) and exits with its command's
//! code.

use std::process::ExitCode;

use job_agent::Settings;

fn main() -> ExitCode {
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("job-agent: starting the runtime failed: {error}");
            return ExitCode::FAILURE;
        }
    };
    runtime.block_on(job_agent::run(&Settings::from_env()))
}
