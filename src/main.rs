//! SigmaOS-rpm-ostree — thin CLI entry point.
//!
//! The library lives in `src/lib.rs`; this binary only wires argv/stdout.

use sigmaos_rpm_ostree_lib::Component;

fn main() {
    let mut component = Component::new();
    if let Err(e) = component.init().and_then(|_| component.run()) {
        eprintln!("SigmaOS-rpm-ostree: {e}");
        std::process::exit(1);
    }
    println!("SigmaOS-rpm-ostree: ok");
}
