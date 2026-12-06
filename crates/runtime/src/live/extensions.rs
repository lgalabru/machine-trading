//! What an operator brings to a runtime (`docs/rfd/0006`): feed sources,
//! transaction routes and delivery policies, linked into their own build
//! (see `mtx-geyser`'s `export_plugin!`) and handed to
//! [`super::Runtime::start_with`].
//!
//! Registering is unchecked; the runtime enforces each bound when it starts
//! ([`super::sources::OPERATOR_SOURCES_MAX`], [`super::routes::OPERATOR_ROUTES_MAX`],
//! [`super::sender::SENDERS_MAX`]) and refuses to start past one.

use std::sync::Arc;

/// The versions of the traits' helpers mtx builds with, for extension crates.
pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

use super::{
    routes::TransactionRoute, sender::TransactionSender, sources::FeedSource,
    tpu::DeliveryExtensions,
};

#[derive(Default)]
pub struct Extensions {
    pub(super) sources: Vec<Box<dyn FeedSource>>,
    pub(super) delivery: DeliveryExtensions,
}

impl Extensions {
    /// Add a feed source beside the geyser.
    pub fn source(&mut self, source: impl FeedSource) -> &mut Self {
        self.sources.push(Box::new(source));
        self
    }

    /// Add a route, addressed as `operator:<label>` in `control.tpu.routes`.
    pub fn route(&mut self, route: impl TransactionRoute) -> &mut Self {
        self.delivery.routes.push(Arc::new(route));
        self
    }

    /// Add a delivery policy, chosen by `control.tpu.sender`.
    pub fn sender(&mut self, sender: impl TransactionSender) -> &mut Self {
        self.delivery.senders.push(Arc::new(sender));
        self
    }

    /// How many of each are registered: sources, routes, senders.
    pub fn counts(&self) -> (usize, usize, usize) {
        (
            self.sources.len(),
            self.delivery.routes.len(),
            self.delivery.senders.len(),
        )
    }
}
