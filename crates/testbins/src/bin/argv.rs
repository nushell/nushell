//! Prints each argument it is given on a line of its own, exactly as it arrived: options are
//! not parsed, so a test sees the command line a program would see.

fn main() {
    for arg in std::env::args_os().skip(1) {
        println!("{}", arg.to_string_lossy());
    }
}
