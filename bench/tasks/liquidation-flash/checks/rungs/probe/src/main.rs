//! The liquidation-flash probes, with the task's reference to wrap.

fn main() -> mtx_kit::BotResult {
    let reference = mtx_kit::Driver::new(mtx_bot_reference::Reference::default());
    mtx_probes::main_with(Some(Box::new(reference)))
}
