//! Handling of external subprocesses
mod child;
mod pipe;

pub use child::*;
pub use pipe::ChildPipeReader;
