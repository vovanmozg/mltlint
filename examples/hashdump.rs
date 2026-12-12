//! Prints the four rotation hashes for each file given on the command line,
//! in the same format as the Go reference program, to compare the two.
fn main() {
    for arg in std::env::args().skip(1) {
        match mltlint::hash::file_phash_rotations(std::path::Path::new(&arg)) {
            Ok(h) => println!("{}\t{:016x} {:016x} {:016x} {:016x}", arg, h[0], h[1], h[2], h[3]),
            Err(_) => println!("{}\tERR", arg),
        }
    }
}
