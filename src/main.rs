mod attachments;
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
#[cfg(kani)]
mod kani_proofs;
mod learn;
mod logging;
mod memory;
mod paths;
#[cfg(test)]
mod perf;
#[cfg(test)]
mod perf_tests;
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
mod telegram;
mod telegram_album;
mod telegram_chunk;
mod telegram_interaction;
mod telegram_latex;
mod telegram_markdown;
mod telegram_outbox;
mod telegram_rich;
mod telegram_send_errors;
mod telegram_table;
mod tools;
mod transcript;
mod turn;
mod turn_loop;
mod update;
mod usage;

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
