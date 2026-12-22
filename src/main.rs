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
mod spill;
mod store;
mod subagent;
mod telegram;
mod title;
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
    std::panic::set_hook(Box::new(|info| {
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "unknown".to_string());
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|text| (*text).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "non-string panic payload".to_string());
        let thread = std::thread::current()
            .name()
            .unwrap_or("<unnamed>")
            .to_string();
        log::error!("panic: 线程={thread} 位置={location} 消息={payload}");
        eprintln!("panic: thread={thread} location={location} message={payload}");
    }));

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
        log::error!("pish 命令执行失败: 错误={err:#}");
        eprintln!("{err:?}");
        std::process::exit(1);
    }
}
