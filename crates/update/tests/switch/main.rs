//! Without the test harness, because the test program plays the part of the updated program as well.
#[cfg(windows)]
mod windows;

fn main() {
    #[cfg(windows)]
    windows::main();
}
