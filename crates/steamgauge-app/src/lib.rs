//! One binary, two front ends: a window when opened like an application, the pipeline when given
//! arguments. The library is the program, and `main.rs` only calls [`run`].
//! [`reference`](mod@reference) is shown outside for the documentation site's tables.

mod cli;
mod clients;
mod mcp;
mod prompts;
pub mod reference;
mod ui;
mod update;

/// Every subcommand and argument is a nested builder call, so an unoptimised build overflows the
/// default Windows main-thread stack before reaching any command.
///
/// Reserved address space only. Anything calling `reference::command()` needs it too.
pub const CLI_STACK: usize = 32 * 1024 * 1024;

#[must_use]
pub fn panic_message(payload: &(dyn std::any::Any + Send)) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("no message")
}

/// # Errors
///
/// Fails where the window cannot open or the command given fails.
pub fn run() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).is_some() {
        // The window has to stay on the main thread. The pipeline does not, so only it moves.
        return std::thread::Builder::new()
            .stack_size(CLI_STACK)
            .name("steamgauge-cli".to_owned())
            .spawn(|| tokio::runtime::Runtime::new()?.block_on(cli::run()))?
            .join()
            .map_err(|panic| {
                anyhow::anyhow!("the command panicked: {}", panic_message(&*panic))
            })?;
    }
    ui::run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_with_a_literal_message_is_reported_with_it() {
        let payload: Box<dyn std::any::Any + Send> = Box::new("out of room");
        assert_eq!(panic_message(&*payload), "out of room");
    }

    #[test]
    fn a_panic_with_a_formatted_message_is_reported_with_it() {
        let payload: Box<dyn std::any::Any + Send> = Box::new(String::from("3 games"));
        assert_eq!(panic_message(&*payload), "3 games");
    }

    #[test]
    fn a_panic_with_no_message_is_said_to_have_none() {
        let payload: Box<dyn std::any::Any + Send> = Box::new(7_u8);
        assert_eq!(panic_message(&*payload), "no message");
    }
}
