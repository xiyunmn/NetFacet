#[cfg(windows)]
fn main() {
    if let Err(error) = netfacet_service::service::dispatch() {
        eprintln!("NetFacetService: {error}");
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("NetFacetService requires Windows");
    std::process::exit(1);
}
