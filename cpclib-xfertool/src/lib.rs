#[cfg(feature = "interactive")]
pub mod interact;
pub mod parser;

use cpclib_common::camino::Utf8PathBuf;
use cpclib_common::clap::{self, Command, CommandFactory, Parser, Subcommand};
use cpclib_common::existing_utf8pathbuf_value_parser;
use cpclib_xfer::{CpcXfer, send_and_run_file};
#[cfg(feature = "watch")]
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

pub mod built_info {
    include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

/// RUST version of the communication tool between a PC and a CPC through the CPC Wifi card
#[derive(Parser, Debug)]
#[command(name = "CPC xfer to M4", author = "Krusty/Benediction", version = built_info::PKG_VERSION)]
pub struct XferArgs {
    /// Specify the address of the M4. This argument is optional. If not set up, the content of the environment variable CPCIP is used.
    #[arg(value_name = "CPCADDR")]
    pub address: Option<String>,

    #[command(subcommand)]
    pub command: Option<XferCommand>
}

#[derive(Subcommand, Debug)]
pub enum XferCommand {
    /// Reboot M4.
    #[command(name = "-r")]
    ResetM4,
    /// Reboot CPC.
    #[command(name = "-s")]
    ResetCpc,
    /// Upload the given file in the current folder or the provided one
    #[command(name = "-p")]
    Upload {
        /// Filename to send to the CPC
        #[arg(value_parser = existing_utf8pathbuf_value_parser)]
        fname: Utf8PathBuf
    },
    /// Upload a file on the M4 in the /tmp folder and launch it. V3 snapshots are automatically downgraded to V2 version
    #[command(name = "-y")]
    UploadAndRun {
        /// Watch the file and resend it on the M4 if modified (so xfer does not end when started with this option).
        #[cfg(feature = "watch")]
        #[arg(short, long)]
        watch: bool,

        /// Filename to send and execute. Can be an executable (Amsdos header expected) or a snapshot V2
        #[arg(value_parser = existing_utf8pathbuf_value_parser)]
        fname: Utf8PathBuf
    },
    /// Execute a file on the cpc (executable or snapshot)
    #[command(name = "-x")]
    Run {
        /// Filename to execute on the CPC
        fname: String
    },
    /// Display contents of the M4
    #[command(name = "--ls")]
    Ls,
    /// Display the current working directory selected on the M4
    #[command(name = "--pwd")]
    Pwd,
    /// Change of current directory in the M4.
    #[command(name = "--cd")]
    Cd {
        /// Directory to move on. Must exists
        directory: String
    },
    /// Start an interactive session
    #[cfg(feature = "interactive")]
    #[command(name = "--interactive")]
    Interactive
}

/// Build the clap Command for xfertool
pub fn build_args_parser() -> Command {
    XferArgs::command()
}

pub fn process(args: &XferArgs, o: &dyn cpclib_common::event::EventObserver) -> anyhow::Result<()> {
    let failed = |e: &dyn std::fmt::Display| anyhow::Error::msg(e.to_string());

    // Retreivethe hostname from the args or from the environment
    let hostname =
        match &args.address {
            Some(address) => address.clone(),
            None => std::env::var("CPCIP").map_err(|_| {
                anyhow::Error::msg(
                    "You should provide the CPCADDR argument or set the CPCIP environmeent variable"
                )
            })?
        };

    let xfer = CpcXfer::new(hostname);

    match &args.command {
        None => {},
        Some(XferCommand::ResetM4) => xfer.reset_m4().map_err(|e| failed(&e))?,
        Some(XferCommand::ResetCpc) => xfer.reset_cpc().map_err(|e| failed(&e))?,
        Some(XferCommand::Upload { fname }) => {
            send_and_run_file(&xfer, fname, false).map_err(|e| failed(&e))?;
        },
        Some(XferCommand::UploadAndRun {
            fname,
            #[cfg(feature = "watch")]
            watch
        }) => {
            // Simple file sending
            send_and_run_file(&xfer, fname, true).map_err(|e| failed(&e))?;

            #[cfg(feature = "watch")]
            if *watch {
                send_when_modified(&xfer, fname, o)?;
            }
        },
        Some(XferCommand::Run { fname }) => xfer.run(fname).map_err(|e| failed(&e))?,
        Some(XferCommand::Ls) => {
            let content = xfer.current_folder_content().map_err(|e| failed(&e))?;
            for file in content.files() {
                o.emit_stdout(&format!("{file:?}\n"));
            }
        },
        Some(XferCommand::Pwd) => {
            let cwd = xfer.current_working_directory().map_err(|e| failed(&e))?;
            o.emit_stdout(&format!("{cwd}\n"));
        },
        Some(XferCommand::Cd { directory }) => {
            xfer.cd(directory).map_err(|e| failed(&e))?;
        },
        #[cfg(feature = "interactive")]
        Some(XferCommand::Interactive) => {
            o.emit_stdout("Benediction welcomes you to the interactive mode for M4.\n");
            interact::XferInteractor::start(&xfer);
        }
    }

    Ok(())
}

/// Sends and runs the file again each time it is modified, for ever.
#[cfg(feature = "watch")]
fn send_when_modified(
    xfer: &CpcXfer,
    fname: &Utf8PathBuf,
    o: &dyn cpclib_common::event::EventObserver
) -> anyhow::Result<()> {
    o.emit_stdout(
        "I will not stop and redo the operation when detecting a modification of the file\n"
    );
    let (tx, rx) = std::sync::mpsc::channel();
    let mut watcher =
        RecommendedWatcher::new(move |res| tx.send(res).unwrap(), notify::Config::default())?;

    watcher.watch(fname.as_std_path(), RecursiveMode::NonRecursive)?;

    for res in rx {
        if let Ok(notify::event::Event {
            kind: notify::event::EventKind::Modify(_) | notify::event::EventKind::Create(_),
            ..
        }) = res
        {
            let _ = send_and_run_file(xfer, fname, true);
        }
    }
    Ok(())
}
