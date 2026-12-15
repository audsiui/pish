use anyhow::Result;
use flexi_logger::{Cleanup, Criterion, FileSpec, Logger, Naming};

use crate::paths::PishPaths;

pub fn init(paths: &PishPaths, component: &str) -> Result<()> {
    Logger::try_with_env_or_str("info")?
        // The daemon and the CLI share this file; appending keeps a CLI
        // invocation from truncating the daemon's live log.
        .append()
        .log_to_file(
            FileSpec::default()
                .directory(paths.logs.clone())
                .basename("pish")
                .suffix("log"),
        )
        .rotate(
            Criterion::Size(10_000_000),
            Naming::Timestamps,
            Cleanup::KeepLogFiles(5),
        )
        .format_for_files(flexi_logger::detailed_format)
        .start()?;
    log::info!("{component} starting");
    Ok(())
}
