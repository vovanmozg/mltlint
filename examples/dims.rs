fn main() {
    for p in std::env::args().skip(1) {
        let d = std::fs::read(&p).unwrap();
        match mltlint::goimage::decode(&d) {
            Ok((img, _)) => { let b = img.bounds(); println!("{}x{}", b.dx(), b.dy()); }
            Err(e) => println!("ERR {e}"),
        }
    }
}
