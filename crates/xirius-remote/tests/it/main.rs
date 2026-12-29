//! The integration tests of xirius-remote, in one test executable (ARC-052). Every endpoint is
//! made with `Settings::loopback()`: 127.0.0.1 only, no relay, no DNS, nothing sent off the
//! machine.
//!
//! A test's name is `<file>::<test>`: `cargo test -p xirius-remote --test it link::`.

mod close;
mod link;
mod lost;
mod update;
