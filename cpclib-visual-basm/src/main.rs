use std::sync::Arc;

use cpclib_basm::*;
use cpclib_common::clap::FromArgMatches;

/// #[cfg(not(target_arch = "wasm32"))]
fn main() {
    let app = build_args_parser();
    claui::run(app, |matches| {
        let args = BasmArgs::from_arg_matches(matches).expect("claui follows the command line");

        match process(&args, Arc::new(())) {
            Ok((_env, warnings)) => {
                let warnings = warnings.iter().map(|w| format!("{w}")).collect::<Vec<_>>();

                eprintln!("{warnings:?}");
            },
            Err(e) => {
                eprintln!("{e}");
            }
        }
    })
    .unwrap();
}
