//! mltlint: finds visually similar images in an unsorted directory by
//! comparing perceptual hashes against a directory of originals.
//!
//! Rust port of the Go version (github.com/vovanmozg/mltlint). Hashes,
//! reports and the shell script match the Go version's output.

pub mod cache;
pub mod cli;
pub mod comparator;
pub mod goimage;
pub mod gopath;
mod goprint;
pub mod hash;
pub mod phash;
pub mod progress;
pub mod report;
pub mod resize;
pub mod scanner;
pub mod video;
