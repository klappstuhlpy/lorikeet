#[tokio::main]
async fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--version") => println!("lorikeet {}", env!("CARGO_PKG_VERSION")),
        Some("list") => match lorikeet_discovery::discover(std::time::Duration::from_secs(4)).await {
            Ok(rs) => {
                for r in rs {
                    let addrs: Vec<String> = r.addrs.iter().map(|a| a.to_string()).collect();
                    println!("{}\t{}\t{}\t{}", r.name, r.model, addrs.join(","), r.port);
                }
            }
            Err(e) => {
                eprintln!("discovery failed: {e}");
                std::process::exit(1);
            }
        },
        _ => eprintln!("usage: lorikeet [--version | list]"),
    }
}
