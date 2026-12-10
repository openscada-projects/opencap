//! The node manager of the tag address space: an in-memory address space whose variables are read-only,
//! with a server-wide cap on monitored items (`BadTooManyMonitoredItems` per item) and the counters the status
//! page and `/metrics` show. The stack's own simple node manager has neither: its only cap is per subscription,
//! and it keeps a sampler thread for read callbacks this server never registers (D-396).

use std::collections::HashSet;
use std::sync::Mutex;

use async_trait::async_trait;
use opcua::server::address_space::{AddressSpace, NodeType};
use opcua::server::diagnostics::NamespaceMetadata;
use opcua::server::node_manager::memory::{InMemoryNodeManager, InMemoryNodeManagerBuilder, InMemoryNodeManagerImpl};
use opcua::server::node_manager::{
    MonitoredItemRef, NodeManagerBuilder, ParsedReadValueId, RequestContext, ServerContext, WriteNode,
};
use opcua::server::{CreateMonitoredItem, MonitoredItemHandle, SubscriptionCache};
use opcua::sync::RwLock;
use opcua::types::{AttributeId, DataValue, NodeId, NumericRange, StatusCode, TimestampsToReturn};

use crate::status::OpcUaStatus;

/// Puts `values` in the address space and tells the monitored items. The stack's own `set_values` samples a value for
/// each item with the item's IndexRange, and the item then applies the range again, so a slice of an array was sliced
/// twice (`1:2` reported the third element alone). Here an item is given the whole value and slices it once (D-471).
pub fn set_values(nm: &TagNodeManager, subscriptions: &SubscriptionCache, values: Vec<(NodeId, DataValue)>) {
    let mut space = nm.address_space().write();
    let mut changed = Vec::with_capacity(values.len());
    for (id, value) in values {
        if let Some(NodeType::Variable(v)) = space.find_mut(&id) {
            v.set_data_value(value);
            changed.push(id);
        }
    }
    subscriptions.maybe_notify(changed.iter().map(|id| (id, AttributeId::Value)), |id, attribute, _range, encoding| {
        space.find(id)?.as_node().get_attribute(TimestampsToReturn::Both, attribute, &NumericRange::None, encoding)
    });
}

/// The node manager type `handle.node_managers().get_of_type::<TagNodeManager>()` finds.
pub type TagNodeManager = InMemoryNodeManager<TagNodes>;

pub struct TagNodes {
    namespace: NamespaceMetadata,
    name: String,
    status: OpcUaStatus,
    max_items: usize,
    /// The value items this manager accepted (the cap counts them; an item of another attribute is not capped).
    items: Mutex<HashSet<MonitoredItemHandle>>,
}

struct Builder {
    namespace: NamespaceMetadata,
    name: String,
    status: OpcUaStatus,
    max_items: usize,
}

impl opcua::server::node_manager::memory::InMemoryNodeManagerImplBuilder for Builder {
    type Impl = TagNodes;

    fn build(mut self, context: ServerContext, address_space: &mut AddressSpace) -> TagNodes {
        {
            let mut tree = context.type_tree.write();
            self.namespace.namespace_index = tree.namespaces_mut().add_namespace(&self.namespace.namespace_uri);
        }
        address_space.add_namespace(&self.namespace.namespace_uri, self.namespace.namespace_index);
        TagNodes {
            namespace: self.namespace,
            name: self.name,
            status: self.status,
            max_items: self.max_items,
            items: Mutex::new(HashSet::new()),
        }
    }
}

/// The builder for the server: `max_items` is the server-wide cap over every session.
pub fn tag_node_manager(
    namespace: NamespaceMetadata,
    name: &str,
    status: OpcUaStatus,
    max_items: usize,
) -> impl NodeManagerBuilder {
    InMemoryNodeManagerBuilder::new(Builder { namespace, name: name.to_string(), status, max_items })
}

#[async_trait]
impl InMemoryNodeManagerImpl for TagNodes {
    async fn init(&self, _address_space: &mut AddressSpace, _context: ServerContext) {}

    fn name(&self) -> &str {
        &self.name
    }

    fn namespaces(&self) -> Vec<NamespaceMetadata> {
        vec![self.namespace.clone()]
    }

    async fn create_value_monitored_items(
        &self,
        context: &RequestContext,
        address_space: &RwLock<AddressSpace>,
        items: &mut [&mut &mut CreateMonitoredItem],
    ) {
        // the whole value: the stack applies the item's IndexRange to the initial value itself, so a value read with
        // the range would be sliced twice (D-471; 1:2 of an array gave its third element alone)
        let whole: Vec<ParsedReadValueId> = items
            .iter()
            .map(|r| ParsedReadValueId { index_range: NumericRange::None, ..r.item_to_monitor().clone() })
            .collect();
        let to_read: Vec<&ParsedReadValueId> = whole.iter().collect();
        let values = self.read_values(context, address_space, &to_read, 0.0, TimestampsToReturn::Both).await;
        for (value, item) in values.into_iter().zip(items.iter_mut()) {
            if value.status() == StatusCode::BadAttributeIdInvalid {
                item.set_status(StatusCode::BadAttributeIdInvalid);
                continue;
            }
            if value.status() == StatusCode::BadNodeIdUnknown {
                // the stack's default would make this item Good and never report a value
                item.set_status(StatusCode::BadNodeIdUnknown);
                continue;
            }
            {
                let mut held = self.items.lock().unwrap_or_else(|e| e.into_inner());
                if held.len() >= self.max_items {
                    drop(held);
                    self.status.item_refused();
                    item.set_status(StatusCode::BadTooManyMonitoredItems);
                    continue;
                }
                held.insert(item.handle());
                self.status.set_items(held.len());
            }
            item.set_initial_value(value);
            item.set_status(StatusCode::Good);
        }
    }

    async fn delete_monitored_items(&self, _context: &RequestContext, items: &[&MonitoredItemRef]) {
        let mut held = self.items.lock().unwrap_or_else(|e| e.into_inner());
        for it in items {
            held.remove(&it.handle());
        }
        self.status.set_items(held.len());
    }

    /// Nothing is written here: a variable is `CurrentRead` for every user, so the address space refuses the
    /// write with `BadNotWritable` before any value is touched (ADR-0008, RFC 0002 phase 2 is the way a tag
    /// becomes writable). A node that is not a variable, or does not exist, gets its own status.
    async fn write(
        &self,
        context: &RequestContext,
        address_space: &RwLock<AddressSpace>,
        nodes_to_write: &mut [&mut WriteNode],
    ) -> Result<(), StatusCode> {
        let mut space = address_space.write();
        let tree = context.type_tree.read();
        for write in nodes_to_write {
            // The stack checks the user's access level first and answers BadUserAccessDenied; here the node's own
            // AccessLevel lacks CurrentWrite for everybody, which Part 4 5.10.4 answers with BadNotWritable.
            let status = match space.validate_node_write(context, write.value(), &*tree) {
                Err(StatusCode::BadUserAccessDenied) | Ok(_) => StatusCode::BadNotWritable,
                Err(e) => e,
            };
            write.set_status(status);
        }
        Ok(())
    }
}
