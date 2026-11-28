mod prototype;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("prototype") => prototype::run(&args[1..]),
        _ => {
            eprintln!("usage: cmremote-gpui prototype …");
            std::process::exit(2);
        }
    }
}
