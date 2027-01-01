use clap::Parser;
use cpclib_cc::cli::{Args, run};

fn main() {
    let args = Args::parse();
    // the parser of BASM needs a big stack, as in its own `main`
    let result = std::thread::Builder::new()
        .stack_size(1024 * 1024 * 1024)
        .spawn(move || run(args).map_err(|e| e.to_string()))
        .expect("a thread can be created")
        .join();
    match result {
        Ok(Ok(())) => {},
        Ok(Err(message)) => {
            eprintln!("{}", message.trim_end());
            std::process::exit(1);
        },
        Err(_) => std::process::exit(101)
    }
}
