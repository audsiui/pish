mod attachments;
mod channel;
mod clarify_text;
mod cli;
mod compress;
mod compression;
mod config;
mod cron;
mod daemon;
mod defaults;
mod doctor;
mod handoff;
mod ipc;
mod janitor;
mod logging;
mod memory;
mod memory_bank;
mod notifications;
mod paths;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod perf_tests;
mod preset;
mod process;
mod prompt;
mod prompt_text;
mod protocol;
mod provider;
mod reasoning;
mod report;
mod review;
mod service;
mod session;
mod shell;
mod skill_usage;
mod store;
mod subagent;
mod telegram;
mod tools;
mod transcript;
mod turn;
mod turn_loop;
mod update;
mod usage;
mod webui;

use clap::Parser;

fn main() {
    let cli = cli::Cli::parse();
    let paths = match paths::PishPaths::resolve() {
        Ok(paths) => paths,
        Err(err) => {
            eprintln!("{err:?}");
            std::process::exit(1);
        }
    };
    if let Err(err) = paths.ensure().and_then(|()| logging::init(&paths, "pish")) {
        eprintln!("{err:?}");
        std::process::exit(1);
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("{err:?}");
            std::process::exit(1);
        }
    };

    if let Err(err) = cli::run(cli, paths, &runtime) {
        eprintln!("{err:?}");
        std::process::exit(1);
    }
}
