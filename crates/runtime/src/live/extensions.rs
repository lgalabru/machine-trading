//! What an operator brings to a runtime (`docs/rfd/0006`, `docs/rfd/0007`):
//! feed sources, transaction routes and delivery policies, inclusion
//! policies ([`super::inclusion`]), and decoders,
//! predictors and wake filters of pending intents ([`super::pending`]),
//! linked into their own build (see `mtx-geyser`'s `export_plugin!`) and
//! handed to [`super::Runtime::start_with`].
//!
//! Registering is unchecked; the runtime enforces each bound when it starts
//! ([`super::sources::OPERATOR_SOURCES_MAX`], [`super::routes::OPERATOR_ROUTES_MAX`],
//! [`super::sender::SENDERS_MAX`], [`mtx_core::inclusion::POLICIES_MAX`],
//! [`super::pending::OPERATOR_DECODERS_MAX`],
//! [`super::pending::OPERATOR_PREDICTORS_MAX`],
//! [`super::pending::OPERATOR_WAKE_FILTERS_MAX`]) and refuses to start past
//! one.

use std::sync::Arc;

/// The versions of the traits' helpers mtx builds with, for extension crates.
pub use async_trait::async_trait;
pub use tokio_util::sync::CancellationToken;

use super::{
    inclusion::InclusionPolicy,
    pending::{PendingDecoder, PendingExtensions, Predictor, WakeFilter},
    routes::TransactionRoute,
    sender::TransactionSender,
    sources::FeedSource,
    tpu::DeliveryExtensions,
};

#[derive(Default)]
pub struct Extensions {
    pub(super) sources: Vec<Box<dyn FeedSource>>,
    pub(super) delivery: DeliveryExtensions,
    pub(super) pending: PendingExtensions,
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

    /// Add an inclusion policy, chosen by its label in a strategy's
    /// `bundle.inclusion` (`docs/rfd/0013-inclusion-policies.md`).
    pub fn inclusion(&mut self, policy: impl InclusionPolicy) -> &mut Self {
        self.delivery.inclusion.push(Arc::new(policy));
        self
    }

    /// Add a decoder of pending intents, asked before mtx's for the
    /// programs it claims.
    pub fn decoder(&mut self, decoder: impl PendingDecoder) -> &mut Self {
        self.pending.decoders.push(Arc::new(decoder));
        self
    }

    /// Add a predictor, asked before mtx's on each predicting desk's step.
    pub fn predictor(&mut self, predictor: impl Predictor) -> &mut Self {
        self.pending.predictors.push(Arc::new(predictor));
        self
    }

    /// Add a wake filter, chosen by its label in a strategy's
    /// `pending.filter`.
    pub fn wake_filter(&mut self, filter: impl WakeFilter) -> &mut Self {
        self.pending.wake_filters.push(Arc::new(filter));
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

    /// How many pending-intent extensions are registered: decoders,
    /// predictors, wake filters.
    pub fn pending_counts(&self) -> (usize, usize, usize) {
        self.pending.counts()
    }
}
