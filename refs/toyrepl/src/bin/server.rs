fn main() {
    driver::assert::sink::start();
    let args: Vec<String> = std::env::args().collect();
    match toyrepl::server::Args::parse(&args) {
        Ok(a) => toyrepl::server::run(&a),
        Err(e) => {
            eprintln!("toyrepl-server: {e}");
            std::process::exit(2);
        }
    }
}
