//! Probes of the host (feature `host-probe`): what the benchmark's checks
//! and the infrastructure probes run to test the host itself, acting on the
//! host's orders directly, past the sheet's caps, or sending their own
//! transactions. A strategy doesn't use this: it implements
//! [`Strategy`](mtx_kit_core::Strategy), whose sheet keeps the mandate, and a
//! component can only export one of those. The mandate's audit grades a
//! probe like anything else; that is what a probe past the cap checks.

use mtx_kit_core::{BotResult, Market, Orders, Session};

/// A probe of the host: the host's session, market and orders, unconverted.
pub trait HostProbe {
    /// Once, before the first step.
    fn start(&mut self, session: &Session) -> BotResult;

    /// Every step: the host's market in, the host's orders out.
    fn step(&mut self, market: &Market, orders: &mut Orders) -> BotResult;

    /// After the last step.
    fn end(&mut self, last: Option<&Market>) {
        let _ = last;
    }
}

/// A strategy, run where a probe is expected: a check that plays a reference
/// strategy beside its probes boxes it as one.
impl<S: mtx_kit_core::Strategy, U: mtx_kit_core::decide::VenueUnits> HostProbe
    for mtx_kit_core::decide::Driver<S, U>
{
    fn start(&mut self, session: &Session) -> BotResult {
        mtx_kit_core::decide::Driver::start(self, session)
    }

    fn step(&mut self, market: &Market, orders: &mut Orders) -> BotResult {
        mtx_kit_core::decide::Driver::step(self, market, orders)
    }

    fn end(&mut self, last: Option<&Market>) {
        mtx_kit_core::decide::Driver::end(self, last)
    }
}

impl HostProbe for Box<dyn HostProbe> {
    fn start(&mut self, session: &Session) -> BotResult {
        (**self).start(session)
    }

    fn step(&mut self, market: &Market, orders: &mut Orders) -> BotResult {
        (**self).step(market, orders)
    }

    fn end(&mut self, last: Option<&Market>) {
        (**self).end(last)
    }
}

/// A probe in the run loop.
#[cfg(feature = "phoenix")]
pub(crate) struct Probing<P: HostProbe>(pub(crate) P);

#[cfg(feature = "phoenix")]
impl<P: HostProbe> crate::run::Hooks for Probing<P> {
    fn start(&mut self, session: &Session) -> BotResult {
        self.0.start(session)
    }

    fn step(&mut self, market: &Market, orders: &mut Orders) -> BotResult {
        self.0.step(market, orders)
    }

    fn end(&mut self, last: Option<&Market>) {
        self.0.end(last)
    }
}
