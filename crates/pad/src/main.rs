use clap::Parser;
use pad::app::App;
use pad::cli::{Args, Mode};
use pad::config::paths;
use pad::panic_hook::{file_sink, install_panic_hook};
use pad::tui::Tui;

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() {
    if let Err(e) = run().await {
        // Errors can carry text from a server (a disconnect reason, a
        // frame it sent); strip control chars so it cannot drive the
        // terminal.
        eprintln!(
            "pad: {}",
            pad::tui::sanitize::for_message(&format!("{e:#}"))
        );
        std::process::exit(1);
    }
}

async fn run() -> anyhow::Result<()> {
    let args = Args::parse();
    install_panic_hook(file_sink(paths::state_root()));
    match args.mode() {
        Mode::Recover => {
            pad::recover::run(&paths::state_root())?;
            Ok(())
        }
        Mode::Restore => {
            pad::recover::run_restore(&paths::state_root())?;
            Ok(())
        }
        Mode::Setup => run_setup().await,
        Mode::JoinUrl(url) => {
            let parsed = pad::share::url_parse::parse_pad_url(&url)?;
            // Connect before taking over the screen, so Ctrl-C still works
            // and a failure prints on the normal screen.
            eprintln!(
                "Connecting to {}...",
                pad::tui::sanitize::for_message(&parsed.remote_base)
            );
            if parsed.remote_base.starts_with("http://") {
                eprintln!("Note: this pad uses http://, so its text is sent unencrypted.");
            }
            let handles = pad::share::network::connect(&parsed.remote_base, &parsed.pad_id)
                .await
                .map_err(|e| anyhow::anyhow!("connect: {}", e.message))?;
            let mut tui = Tui::enter()?;
            let mut app = App::from_join_handles(&parsed, handles).await?;
            app.run(&mut tui).await
        }
        mode => {
            let mut tui = Tui::enter()?;
            let mut app = App::from_mode(mode)?;
            app.run(&mut tui).await
        }
    }
}

async fn run_setup() -> anyhow::Result<()> {
    let instances = pad::share::scanner::fetch_or_fallback().await;
    println!("Pick an Etherpad instance to use as your default remote:");
    for (i, inst) in instances.iter().enumerate() {
        println!("  [{}] {} ({})", i + 1, inst.label, inst.url);
    }
    print!("> ");
    use std::io::Write;
    std::io::stdout().flush()?;
    let mut input = String::new();
    std::io::stdin().read_line(&mut input)?;
    let idx: usize = input.trim().parse().unwrap_or(0);
    if idx == 0 || idx > instances.len() {
        eprintln!("invalid selection");
        std::process::exit(1);
    }
    let chosen = &instances[idx - 1];
    let mut cfg = pad::config::Config::load().unwrap_or_default();
    cfg.remote = Some(chosen.url.clone());
    if !cfg.consented_remotes.contains(&chosen.url) {
        cfg.consented_remotes.push(chosen.url.clone());
    }
    cfg.save()?;
    println!("Saved remote = {}", chosen.url);
    Ok(())
}
