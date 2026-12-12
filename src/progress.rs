//! Phase progress on a terminal (redrawn in place) or a plain stream.

use std::io::Write;

/// In plain mode with an unknown total, print a line every this many files.
const PLAIN_UNKNOWN_STEP: usize = 10000;

pub struct Printer<W: Write> {
    w: W,
    tty: bool,
    label: String,
    last_decade: usize,
    last_step: usize,
}

impl<W: Write> Printer<W> {
    pub fn new(w: W, tty: bool, label: &str) -> Self {
        Printer { w, tty, label: label.to_string(), last_decade: 0, last_step: 0 }
    }

    /// Renders the current state; total 0 means unknown.
    pub fn update(&mut self, done: usize, total: usize) {
        if self.tty {
            let _ = write!(self.w, "\r{}", self.line(done, total));
            let _ = self.w.flush();
            return;
        }
        // A known total prints every 10%; an unknown one (0) every
        // PLAIN_UNKNOWN_STEP files.
        if let Some(decade) = (done * 10).checked_div(total) {
            if decade > self.last_decade {
                self.last_decade = decade;
                let _ = writeln!(self.w, "{}", self.line(done, total));
            }
            return;
        }
        let step = done / PLAIN_UNKNOWN_STEP;
        if step > self.last_step {
            self.last_step = step;
            let _ = writeln!(self.w, "{}", self.line(done, total));
        }
    }

    /// Renders the final state and ends the line.
    pub fn finish(&mut self, done: usize, total: usize) {
        if self.tty {
            let _ = writeln!(self.w, "\r{}", self.line(done, total));
        } else {
            let _ = writeln!(self.w, "{}", self.line(done, total));
        }
        let _ = self.w.flush();
    }

    fn line(&self, done: usize, total: usize) -> String {
        if total == 0 {
            format!("{}: {}", self.label, done)
        } else {
            format!("{}: {}/{} ({}%)", self.label, done, total, done * 100 / total)
        }
    }

    pub fn into_inner(self) -> W {
        self.w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn out(p: Printer<Vec<u8>>) -> String {
        String::from_utf8(p.into_inner()).unwrap()
    }

    // Ported from the Go tests (progress_test.go).

    #[test]
    fn progress_tty() {
        let mut p = Printer::new(Vec::new(), true, "phash");
        p.update(1234, 71764);
        assert_eq!(String::from_utf8_lossy(&p.w), "\rphash: 1234/71764 (1%)");
        p.update(35882, 71764);
        assert_eq!(out(p), "\rphash: 1234/71764 (1%)\rphash: 35882/71764 (50%)");
    }

    #[test]
    fn progress_tty_finish() {
        let mut p = Printer::new(Vec::new(), true, "phash");
        p.update(100, 200);
        p.finish(200, 200);
        assert!(out(p).ends_with("\rphash: 200/200 (100%)\n"));
    }

    #[test]
    fn progress_tty_unknown() {
        let mut p = Printer::new(Vec::new(), true, "scanning");
        p.update(500, 0);
        assert_eq!(out(p), "\rscanning: 500");
    }

    #[test]
    fn progress_plain() {
        let mut p = Printer::new(Vec::new(), false, "phash");
        p.update(50, 1000);
        assert!(p.w.is_empty());
        p.update(101, 1000);
        assert_eq!(String::from_utf8_lossy(&p.w), "phash: 101/1000 (10%)\n");
        p.update(150, 1000);
        assert_eq!(String::from_utf8_lossy(&p.w), "phash: 101/1000 (10%)\n");
        p.update(999, 1000);
        assert_eq!(out(p), "phash: 101/1000 (10%)\nphash: 999/1000 (99%)\n");
    }

    #[test]
    fn progress_plain_unknown() {
        let mut p = Printer::new(Vec::new(), false, "scanning");
        p.update(9999, 0);
        assert!(p.w.is_empty());
        p.update(10001, 0);
        assert_eq!(String::from_utf8_lossy(&p.w), "scanning: 10001\n");
        p.update(15000, 0);
        assert_eq!(String::from_utf8_lossy(&p.w), "scanning: 10001\n");
        p.update(20000, 0);
        assert_eq!(out(p), "scanning: 10001\nscanning: 20000\n");
    }

    #[test]
    fn progress_plain_finish() {
        let mut p = Printer::new(Vec::new(), false, "phash");
        p.finish(1000, 1000);
        assert_eq!(out(p), "phash: 1000/1000 (100%)\n");
    }
}
