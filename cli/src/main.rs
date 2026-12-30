//! The `why-installed` command.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "import does not read the logs yet")
)]
mod apt_log;
#[cfg_attr(not(test), expect(dead_code, reason = "no command reports errors yet"))]
mod error;
#[cfg(test)]
mod random;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "import does not read the history yet")
)]
mod shell_history;
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no command uses the database yet")
)]
mod store;

fn main() {}
