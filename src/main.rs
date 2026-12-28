mod app;
mod jj;
mod tree;
mod wrap;

use std::io::stdout;
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;

use anyhow::Result;
use clap::Parser;
use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use ratatui::crossterm::execute;

use crate::app::{App, DiffKey, DiffResult};
use crate::jj::DiffSpec;
use crate::wrap::Diff;

/// Browse the diff of a jj change as a file tree.
///
/// Without arguments, shows the changes in the working-copy commit (`-r @`),
/// like `jj diff`.
#[derive(Parser, Debug)]
#[command(name = "jjt", version)]
struct Args {
    /// Show changes in these revisions
    #[arg(short, long = "revisions", visible_alias = "revision", value_name = "REVSETS",
          conflicts_with_all = ["from", "to"])]
    revisions: Vec<String>,

    /// Show changes from this revision
    #[arg(short, long, value_name = "REVSET")]
    from: Option<String>,

    /// Show changes to this revision
    #[arg(short, long, value_name = "REVSET")]
    to: Option<String>,

    /// Show Git-format diffs instead of your configured diff format
    #[arg(long)]
    git: bool,

    /// Restrict the diff to these paths
    #[arg(value_name = "FILESETS")]
    filesets: Vec<String>,
}

enum Msg {
    Input(Event),
    Diff(DiffKey, DiffResult),
}

fn main() -> ExitCode {
    let args = Args::parse();
    match try_main(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            let message = format!("{err:#}");
            if message.starts_with("Error") {
                eprintln!("{message}");
            } else {
                eprintln!("Error: {message}");
            }
            ExitCode::FAILURE
        }
    }
}

fn try_main(args: Args) -> Result<()> {
    let spec = DiffSpec {
        revisions: args.revisions,
        from: args.from,
        to: args.to,
        filesets: args.filesets,
        git: args.git,
    };

    let (msg_tx, msg_rx) = mpsc::channel::<Msg>();
    let (req_tx, req_rx) = mpsc::channel::<DiffKey>();
    // Fails before touching the terminal if this isn't a jj repo.
    let mut app = App::new(spec.clone(), req_tx)?;

    let worker_tx = msg_tx.clone();
    thread::spawn(move || {
        while let Ok(mut key) = req_rx.recv() {
            // Only the most recent selection matters.
            while let Ok(newer) = req_rx.try_recv() {
                key = newer;
            }
            let result = jj::diff(&spec, &key.scope, key.width)
                .map(|bytes| Diff::new(app::to_lines(bytes), key.width))
                .map_err(|err| format!("{err:#}"));
            if worker_tx.send(Msg::Diff(key, result)).is_err() {
                break;
            }
        }
    });

    thread::spawn(move || {
        while let Ok(event) = event::read() {
            if msg_tx.send(Msg::Input(event)).is_err() {
                break;
            }
        }
    });

    let mut terminal = ratatui::init();
    execute!(stdout(), EnableMouseCapture)?;
    // ratatui's panic hook restores the terminal but knows nothing about the mouse.
    let restore_terminal = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(stdout(), DisableMouseCapture);
        restore_terminal(info);
    }));
    let result = run(&mut terminal, &mut app, &msg_rx);
    let _ = execute!(stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

fn run(
    terminal: &mut ratatui::DefaultTerminal,
    app: &mut App,
    messages: &mpsc::Receiver<Msg>,
) -> Result<()> {
    while !app.quit {
        terminal.draw(|frame| app.render(frame))?;
        app.request_preview();

        let mut handle = |msg| match msg {
            Msg::Input(event) => app.on_event(event),
            Msg::Diff(key, result) => app.on_diff(key, result),
        };
        handle(messages.recv()?);
        // Process everything queued up (e.g. held keys) before redrawing.
        while let Ok(msg) = messages.try_recv() {
            handle(msg);
        }
    }
    Ok(())
}
