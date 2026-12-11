fn main() {
    let matches = cpclib_devcart::cli::build_args_parser().get_matches();
    if let Err(error) = cpclib_devcart::cli::process(&matches, &()) {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
