//! Extension points for binaries that embed the data plane.
//!
//! A binary that embeds ADP through [`crate::run`] can add its own components to the primary topology. It registers a
//! [`TopologyExtension`] before calling [`crate::run`]; ADP calls each registered extension once, in registration
//! order, after it has added its own pipelines and before it builds the topology.
//!
//! The components that ADP adds, such as the `dd_out` forwarder and the `dd_metrics_encode`,
//! `dd_events_encode`, and `dd_service_checks_encode` encoders, can be connected to by their component IDs. Which of
//! them exist depends on the configuration: an extension should check [`ExtensionContext`] before relying on one.

use std::sync::{Arc, Mutex};

use agent_data_plane_config::SalukiConfiguration;
use saluki_core::topology::TopologyBlueprint;
use saluki_error::{generic_error, GenericError};
use stringtheory::MetaString;

/// What an extension can know about the data plane it extends.
pub struct ExtensionContext {
    /// The resolved configuration.
    pub config: Arc<SalukiConfiguration>,

    /// The hostname that the data plane reports for this host.
    pub hostname: MetaString,

    /// Whether the data plane runs in standalone mode.
    pub standalone_mode: bool,

    /// Whether the DogStatsD pipeline is part of the topology.
    pub dogstatsd_enabled: bool,
}

/// A function that adds components to the primary topology.
pub type TopologyExtension =
    Box<dyn FnOnce(&mut TopologyBlueprint, &ExtensionContext) -> Result<(), GenericError> + Send + 'static>;

static TOPOLOGY_EXTENSIONS: Mutex<Vec<TopologyExtension>> = Mutex::new(Vec::new());

/// Registers an extension of the primary topology.
///
/// Must be called before [`crate::run`]. Each extension is called once.
pub fn register_topology_extension(extension: TopologyExtension) -> Result<(), GenericError> {
    TOPOLOGY_EXTENSIONS
        .lock()
        .map_err(|_| generic_error!("Topology extension registry is poisoned."))?
        .push(extension);
    Ok(())
}

/// Returns `true` if any topology extension is registered.
pub(crate) fn has_topology_extensions() -> bool {
    TOPOLOGY_EXTENSIONS
        .lock()
        .map(|extensions| !extensions.is_empty())
        .unwrap_or(true)
}

/// Applies, and removes, every registered topology extension.
pub(crate) fn apply_topology_extensions(
    blueprint: &mut TopologyBlueprint, context: &ExtensionContext,
) -> Result<(), GenericError> {
    let extensions = std::mem::take(
        &mut *TOPOLOGY_EXTENSIONS
            .lock()
            .map_err(|_| generic_error!("Topology extension registry is poisoned."))?,
    );
    for extension in extensions {
        extension(blueprint, context)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn extensions_run_once_in_registration_order() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);

        for expected in 0..2 {
            register_topology_extension(Box::new(move |_, context| {
                assert_eq!("ext-host", &*context.hostname);
                let call = CALLS.fetch_add(1, Ordering::SeqCst);
                assert_eq!(expected, call);
                Ok(())
            }))
            .expect("registry is usable");
        }

        let context = ExtensionContext {
            config: Arc::new(SalukiConfiguration::default()),
            hostname: MetaString::from("ext-host"),
            standalone_mode: true,
            dogstatsd_enabled: true,
        };
        let registry = saluki_core::accounting::ComponentRegistry::default();
        let mut blueprint = TopologyBlueprint::new("test", &registry);
        apply_topology_extensions(&mut blueprint, &context).expect("extensions apply");
        apply_topology_extensions(&mut blueprint, &context).expect("nothing left to apply");
        assert_eq!(2, CALLS.load(Ordering::SeqCst));
    }
}
