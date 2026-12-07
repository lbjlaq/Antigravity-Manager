pub mod bridge;
pub mod client;
pub mod commands;
pub mod config;
pub mod health;
pub mod passthrough;
pub mod router;

pub use config::{
    EgressProxyMode, ExternalApiConfig, ExternalApiKey, ExternalModelEntry, ExternalProtocol,
    ExternalProvider, ModelPriorityRule, ModelRouteTarget,
};
pub use passthrough::{
    dispatch_with_external_routing, execute_external_candidates, should_fallback_after_native,
};
pub use router::{ExternalCandidate, ExternalExposedModel, ExternalRouter, RoutePlan};
