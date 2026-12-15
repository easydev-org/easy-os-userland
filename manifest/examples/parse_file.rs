//! Parse a manifest buffer produced by `easy-os-kernel/testprog/mkmanifest.py` and
//! print the decoded services/interfaces. Used as an end-to-end wire-compat check:
//! the Python tool writes the bytes, this (the REAL Rust parser used on the boot
//! path) must accept them and see the same explicit interface lists.
//!
//! Run: cargo run --example parse_file -- /path/to/manifest.bin
use std::process::exit;

fn main() {
    let path = match std::env::args().nth(1) {
        Some(p) => p,
        None => { eprintln!("usage: parse_file <manifest.bin>"); exit(2); }
    };
    let buf = std::fs::read(&path).expect("read manifest");
    let mut n = 0usize;
    let mut bad = false;
    match manifest::parse(&buf, |svc| {
        n += 1;
        let name = String::from_utf8_lossy(svc.name);
        print!("svc name={} path={} persist={} ifaces=[", name,
            String::from_utf8_lossy(svc.path), svc.persist);
        for k in 0..svc.ifaces.len() {
            if let Some(it) = svc.ifaces.get(k) {
                if k > 0 { print!(", "); }
                print!("{}:{}", it.ty, it.arg);
            }
        }
        println!("]");
    }) {
        Ok(_) => println!("PARSE_OK services={n}"),
        Err(e) => { println!("PARSE_ERR {e:?}"); bad = true; }
    }
    if bad { exit(1); }
}
