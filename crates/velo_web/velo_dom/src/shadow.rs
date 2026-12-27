//! Shadow DOM v1, `<slot>` distribution, Flat Tree traversal, and Shadow event
//! retargeting / `composedPath()` per the WHATWG DOM Living Standard.

use crate::arena::{Document, NodeData, NodeId, ShadowRootData, ShadowRootMode};

impl Document {
    /// Attaches a new `ShadowRoot` (`open` or `closed`) to `host`.
    ///
    /// Fails if `host` is not an `Element` or already hosts a `ShadowRoot`.
    pub fn attach_shadow(
        &mut self,
        host: NodeId,
        mode: ShadowRootMode,
    ) -> Result<NodeId, &'static str> {
        if !matches!(self.node(host).data, NodeData::Element(_)) {
            return Err("attachShadow target must be an Element");
        }
        if self.node(host).shadow_root.is_some() {
            return Err("Element already hosts a ShadowRoot");
        }
        let sr = self.alloc_node(NodeData::ShadowRoot(ShadowRootData { mode, host }));
        self.node_mut(host).shadow_root = Some(sr);
        Ok(sr)
    }

    /// Returns the `ShadowRoot` attached directly to `host`, if any.
    #[must_use]
    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.node(host).shadow_root
    }

    /// Returns `ShadowRootData` if `node` is a `ShadowRoot`.
    #[must_use]
    pub fn shadow_root_data(&self, node: NodeId) -> Option<ShadowRootData> {
        match self.node(node).data {
            NodeData::ShadowRoot(data) => Some(data),
            _ => None,
        }
    }

    /// Returns the root node (`Document`, `ShadowRoot`, or detached top ancestor) of `node`.
    #[must_use]
    pub fn tree_root(&self, node: NodeId) -> NodeId {
        let mut cur = node;
        while let Some(parent) = self.node(cur).parent {
            cur = parent;
        }
        cur
    }

    /// Returns the enclosing `ShadowRoot` containing `node` (or `node` itself if it is a `ShadowRoot`).
    #[must_use]
    pub fn containing_shadow_root(&self, node: NodeId) -> Option<NodeId> {
        let root = self.tree_root(node);
        matches!(self.node(root).data, NodeData::ShadowRoot(_)).then_some(root)
    }

    /// Returns `true` if `node` is connected to `self.root` (traversing across shadow hosts).
    #[must_use]
    pub fn is_connected(&self, node: NodeId) -> bool {
        let mut cur = node;
        let mut depth = 0_u32;
        while depth < 256 {
            depth += 1;
            let root = self.tree_root(cur);
            if root == self.root {
                return true;
            }
            if let NodeData::ShadowRoot(sr) = self.node(root).data {
                cur = sr.host;
            } else {
                return false;
            }
        }
        false
    }

    /// Returns the slot name of a `<slot>` element (`""` for default unnamed slots).
    #[must_use]
    pub fn slot_name(&self, slot: NodeId) -> &str {
        self.get_attribute(slot, "name").unwrap_or("")
    }

    /// Finds the first `<slot>` inside `shadow_root` with matching `name` in tree order.
    #[must_use]
    pub fn find_slot_by_name(&self, shadow_root: NodeId, name: &str) -> Option<NodeId> {
        self.find_slot_rec(shadow_root, name)
    }

    fn find_slot_rec(&self, node: NodeId, target_name: &str) -> Option<NodeId> {
        if self.tag_name(node) == Some("slot") && self.slot_name(node) == target_name {
            return Some(node);
        }
        let mut cur = self.node(node).first_child;
        while let Some(child) = cur {
            if let Some(found) = self.find_slot_rec(child, target_name) {
                return Some(found);
            }
            cur = self.node(child).next_sibling;
        }
        None
    }

    /// Returns the `<slot>` element to which `node` is assigned in its parent's shadow tree.
    #[must_use]
    pub fn assigned_slot(&self, node: NodeId) -> Option<NodeId> {
        let parent = self.node(node).parent?;
        let sr = self.node(parent).shadow_root?;
        let desired_name = match &self.node(node).data {
            NodeData::Element(_) => self.get_attribute(node, "slot").unwrap_or(""),
            NodeData::Text(_) => "",
            _ => return None,
        };
        self.find_slot_by_name(sr, desired_name)
    }

    /// Returns the nodes assigned to `slot` (`flatten = true` substitutes fallback content
    /// and recursively expands nested `<slot>` elements).
    #[must_use]
    pub fn assigned_nodes(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        if self.tag_name(slot) != Some("slot") {
            return Vec::new();
        }
        let Some(sr) = self.containing_shadow_root(slot) else {
            return Vec::new();
        };
        let Some(sr_data) = self.shadow_root_data(sr) else {
            return Vec::new();
        };
        let target_name = self.slot_name(slot);
        // Only the first `<slot>` in tree order with `target_name` receives matching light children.
        if self.find_slot_by_name(sr, target_name) != Some(slot) {
            return Vec::new();
        }

        let mut direct = Vec::new();
        for child in self.children(sr_data.host) {
            let matches = match &self.node(child).data {
                NodeData::Element(_) => {
                    self.get_attribute(child, "slot").unwrap_or("") == target_name
                }
                NodeData::Text(_) => target_name.is_empty(),
                _ => false,
            };
            if matches {
                direct.push(child);
            }
        }

        if !flatten {
            return direct;
        }

        let source = if direct.is_empty() {
            self.children(slot)
        } else {
            direct
        };
        let mut flattened = Vec::new();
        for item in source {
            if self.tag_name(item) == Some("slot") && self.containing_shadow_root(item).is_some() {
                flattened.extend(self.assigned_nodes(item, true));
            } else {
                flattened.push(item);
            }
        }
        flattened
    }

    /// Returns only the `Element` nodes assigned to `slot`.
    #[must_use]
    pub fn assigned_elements(&self, slot: NodeId, flatten: bool) -> Vec<NodeId> {
        self.assigned_nodes(slot, flatten)
            .into_iter()
            .filter(|&id| matches!(self.node(id).data, NodeData::Element(_)))
            .collect()
    }

    /// Returns all `<slot>` elements inside a shadow root in tree order.
    #[must_use]
    pub fn shadow_slots(&self, shadow_root: NodeId) -> Vec<NodeId> {
        self.find_all_tags(shadow_root, "slot")
    }

    /// Returns the Flat Tree children of `node` (used by style inheritance and layout box generation):
    /// - Shadow host -> direct children of its `ShadowRoot`
    /// - `<slot>` inside a shadow tree -> assigned light-DOM nodes, or slot fallback children if empty
    /// - Regular node -> direct DOM children
    #[must_use]
    pub fn flat_tree_children(&self, node: NodeId) -> Vec<NodeId> {
        if let Some(sr) = self.node(node).shadow_root {
            return self.children(sr);
        }
        if self.tag_name(node) == Some("slot") && self.containing_shadow_root(node).is_some() {
            let assigned = self.assigned_nodes(node, false);
            if !assigned.is_empty() {
                return assigned;
            }
        }
        self.children(node)
    }

    /// Returns the Flat Tree parent of `node`.
    #[must_use]
    pub fn flat_tree_parent(&self, node: NodeId) -> Option<NodeId> {
        if let Some(slot) = self.assigned_slot(node) {
            return Some(slot);
        }
        let parent = self.node(node).parent?;
        if let NodeData::ShadowRoot(sr) = self.node(parent).data {
            return Some(sr.host);
        }
        Some(parent)
    }

    /// Computes the WHATWG DOM event propagation path from `target` upward.
    ///
    /// When `composed == true`, propagation crosses `ShadowRoot` boundaries up to the
    /// shadow host and outer document. When `composed == false`, propagation stops at
    /// the enclosing `ShadowRoot`.
    #[must_use]
    pub fn composed_path(&self, target: NodeId, composed: bool) -> Vec<NodeId> {
        let mut path = Vec::new();
        let mut cur = Some(target);
        let mut guard = 0_u32;

        while let Some(id) = cur {
            if guard > 512 {
                break;
            }
            guard += 1;
            path.push(id);

            if let Some(slot) = self.assigned_slot(id) {
                cur = Some(slot);
                continue;
            }

            if let NodeData::ShadowRoot(sr) = self.node(id).data {
                if composed {
                    cur = Some(sr.host);
                } else {
                    break;
                }
                continue;
            }

            cur = self.node(id).parent;
        }
        path
    }

    /// WHATWG Shadow DOM retargeting algorithm: returns the adjusted `event.target`
    /// visible to a listener attached to `current_target`.
    #[must_use]
    pub fn retarget(&self, target: NodeId, current_target: NodeId) -> NodeId {
        let mut a = target;
        let mut guard = 0_u32;
        while guard < 128 {
            guard += 1;
            let root = self.tree_root(a);
            let NodeData::ShadowRoot(sr) = self.node(root).data else {
                return a;
            };
            if self.is_shadow_including_inclusive_ancestor(root, current_target) {
                return a;
            }
            a = sr.host;
        }
        a
    }

    /// Returns `true` if `ancestor_root` is a shadow-including inclusive ancestor of `node`.
    #[must_use]
    pub fn is_shadow_including_inclusive_ancestor(
        &self,
        ancestor_root: NodeId,
        node: NodeId,
    ) -> bool {
        let mut cur = Some(node);
        let mut guard = 0_u32;
        while let Some(id) = cur {
            if guard > 256 {
                break;
            }
            guard += 1;
            if id == ancestor_root {
                return true;
            }
            if let Some(parent) = self.node(id).parent {
                cur = Some(parent);
            } else if let NodeData::ShadowRoot(sr) = self.node(id).data {
                cur = Some(sr.host);
            } else {
                break;
            }
        }
        false
    }
}
