//! Opt-in graph representation of CLIXML (MS-PSRP §2.2.5) preserving `<Ref>`
//! shared object identity and cyclic references.
//!
//! The default [`parse_clixml`](super::parse_clixml) / [`to_clixml`](super::to_clixml)
//! API represents decoded documents as owned [`PsValue`](super::PsValue) trees:
//! `<Ref RefId="…"/>` is resolved by cloning the target object (breaking cycles
//! to `Null`), and encoding writes every object inline. That is ergonomic and
//! lightweight for the vast majority of PowerShell scripts.
//!
//! When shared object identity or cyclic graphs matter — for instance when
//! inspecting or round-tripping PowerShell graphs with `<Ref RefId="…"/>`
//! edges, DAG diamonds, or self-referential objects — use [`parse_clixml_graph`]
//! and [`to_clixml_graph`]:
//!
//! * Every `<Obj>` element allocates one [`NodeId`] in [`ClixmlGraph`]'s arena
//!   **before** its body is parsed, so both DAG diamonds (`[Ref(0), Ref(0)]`)
//!   and cycles (`0.Self -> Ref(0)`, `0 -> 1 -> 0`) are decoded in `O(V + E)`
//!   memory with zero cloning amplification.
//! * Encoding with [`to_clixml_graph`] is iterative (zero recursion, immune to
//!   stack overflow on deep or cyclic graphs), writes each [`NodeId`] once as
//!   `<Obj RefId="…">`, emits `<Ref RefId="…"/>` for every subsequent or cyclic
//!   occurrence, and deduplicates repeated `<TN>` lists via `<TNRef RefId="…"/>`.
//! * Decoding enforces the exact same untrusted-input bounds as
//!   [`parse_clixml`](super::parse_clixml): [`MAX_NESTING_DEPTH`],
//!   [`DEFAULT_MAX_DECODED_SIZE`] (or a caller-supplied limit via
//!   [`parse_clixml_graph_with_limit`]), `<TNRef>` expansion budgets, and
//!   quadratic-attribute protection.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use indexmap::IndexMap;
use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};
use uuid::Uuid;

use super::decode::{
    DEFAULT_MAX_DECODED_SIZE, MAX_NESTING_DEPTH, TextBudget, entry_size, eof_error, name_attr,
    nesting_depth_error, node_size as ps_node_size, parse_scalar_element, parse_type_names_bounded,
    read_text_bounded, read_xml_event, ref_id_attr, skip_to_end, type_names_budget,
    type_names_size, weight_of_len,
};
use super::encode::{
    RefIdAllocator, base64_encode, escape, escape_attr, format_float, write_simple,
};
use super::{PsObject, PsValue};
use crate::error::{PsrpError, Result};

/// Arena handle referencing a [`GraphObject`] stored inside a [`ClixmlGraph`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(transparent)
)]
pub struct NodeId(usize);

impl NodeId {
    /// Zero-based index of this node inside [`ClixmlGraph::nodes`].
    #[must_use]
    pub const fn index(self) -> usize {
        self.0
    }
}

/// A CLIXML value inside a [`ClixmlGraph`], where `<Obj>` references are kept
/// as [`GraphValue::Ref`] edges rather than cloned inline.
///
/// `Debug` prints every variant as a derive would, except
/// [`SecureString`](Self::SecureString), which is redacted as
/// `SecureString(<redacted>)`.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum GraphValue {
    /// `<Nil/>` or a missing / dangling `<Ref>`.
    Null,
    /// `<B>true</B>` / `<B>false</B>`.
    Bool(bool),
    /// `<SB>…</SB>`.
    I8(i8),
    /// `<By>…</By>`.
    U8(u8),
    /// `<I16>…</I16>`.
    I16(i16),
    /// `<U16>…</U16>`.
    U16(u16),
    /// `<I32>…</I32>`.
    I32(i32),
    /// `<U32>…</U32>`.
    U32(u32),
    /// `<I64>…</I64>`.
    I64(i64),
    /// `<U64>…</U64>`.
    U64(u64),
    /// `<Sg>…</Sg>`.
    F32(f32),
    /// `<Db>…</Db>`.
    Double(f64),
    /// `<D>…</D>`.
    Decimal(String),
    /// `<C>…</C>`.
    Char(char),
    /// `<S>…</S>`.
    String(String),
    /// `<BA>…</BA>`.
    Bytes(Vec<u8>),
    /// `<DT>…</DT>`.
    DateTime(String),
    /// `<TS>…</TS>`.
    Duration(String),
    /// `<G>…</G>`.
    Guid(Uuid),
    /// `<Version>…</Version>`.
    Version(String),
    /// `<URI>…</URI>`.
    Uri(String),
    /// `<XD>…</XD>`.
    Xml(String),
    /// `<SBK>…</SBK>`.
    ScriptBlock(String),
    /// `<SS>…</SS>` — wire-level `SecureString` body (redacted in `Debug` and
    /// `Display`).
    ///
    /// Like [`PsValue::SecureString`](super::PsValue::SecureString), the codec
    /// never encrypts or decrypts this payload itself: on the wire it holds
    /// AES-256-CBC base64 ciphertext. Callers should encrypt secrets via
    /// [`SessionKey::encrypt_secure_string`](crate::SessionKey::encrypt_secure_string)
    /// before placing them here.
    SecureString(String),
    /// `<LST>` / `<IE>` / `<QUE>` / `<STK>`.
    ///
    /// Note: when deserializing untrusted `serde` input (`serde` feature),
    /// use a recursion-limited deserializer (such as `serde_json`'s default
    /// depth limit) to bound arbitrary `List`/`Dict` nesting.
    List(Vec<GraphValue>),
    /// `<DCT>` with `<En>` / `<Key>` / `<Value>` entries.
    Dict(Vec<(GraphValue, GraphValue)>),
    /// Shared reference to a [`GraphObject`] stored in the enclosing
    /// [`ClixmlGraph`].
    Ref(NodeId),
}

impl Drop for GraphValue {
    fn drop(&mut self) {
        // Iteratively drain nested `List` / `Dict` containers so dropping a
        // deeply nested value (for example lifted from a deep `PsValue` or
        // deserialized via `serde`) never overflows the call stack.
        let mut stack = Vec::new();
        match self {
            Self::List(items) => stack.append(items),
            Self::Dict(entries) => {
                for (k, v) in entries.drain(..) {
                    stack.push(k);
                    stack.push(v);
                }
            }
            _ => return,
        }
        while let Some(mut val) = stack.pop() {
            match &mut val {
                Self::List(items) => stack.append(items),
                Self::Dict(entries) => {
                    for (k, v) in entries.drain(..) {
                        stack.push(k);
                        stack.push(v);
                    }
                }
                _ => {}
            }
        }
    }
}

impl_clixml_value_common!(
    GraphValue,
    debug_extra: |f, tuple| Self::Ref(v) => tuple(f, "Ref", v),
    display_extra: |f| Self::Ref(id) => write!(f, "<Ref#{}>", id.index()),
);

impl GraphValue {
    /// Return the referenced [`NodeId`] if this value is [`GraphValue::Ref`].
    #[must_use]
    pub fn as_ref(&self) -> Option<NodeId> {
        if let Self::Ref(id) = self {
            Some(*id)
        } else {
            None
        }
    }
}

impl From<NodeId> for GraphValue {
    fn from(id: NodeId) -> Self {
        Self::Ref(id)
    }
}

/// An `<Obj>` node stored in a [`ClixmlGraph`] arena.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GraphObject {
    /// Named properties from `<MS>` / `<Props>` (plus the synthetic `"_value"`
    /// entry for embedded `<LST>`, `<DCT>`, or scalar children such as enums).
    pub properties: IndexMap<String, GraphValue>,
    /// Type hierarchy from `<TN>` / `<TNRef>` (most-derived first), if any.
    pub type_names: Vec<String>,
    /// Optional `<ToString>` display representation.
    pub to_string: Option<String>,
}

impl GraphObject {
    /// Create an empty object node.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace a property, returning `self` for builder chaining.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: impl Into<GraphValue>) -> Self {
        self.properties.insert(name.into(), value.into());
        self
    }

    /// Attach a type-name hierarchy (most-derived first).
    #[must_use]
    pub fn with_type_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.type_names = names.into_iter().map(Into::into).collect();
        self
    }

    /// Attach a `<ToString>` representation.
    #[must_use]
    pub fn with_to_string(mut self, text: impl Into<String>) -> Self {
        self.to_string = Some(text.into());
        self
    }

    /// Insert or replace a property in place, returning any previous value.
    pub fn insert(
        &mut self,
        name: impl Into<String>,
        value: impl Into<GraphValue>,
    ) -> Option<GraphValue> {
        self.properties.insert(name.into(), value.into())
    }

    /// Look up a property by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&GraphValue> {
        self.properties.get(name)
    }

    /// Return the embedded list if this `<Obj>` wraps a `<LST>` / `<IE>` /
    /// `<QUE>` / `<STK>` under `"_value"`.
    #[must_use]
    pub fn as_list(&self) -> Option<&[GraphValue]> {
        self.properties.get("_value").and_then(GraphValue::as_list)
    }

    /// Return the embedded dictionary if this `<Obj>` wraps a `<DCT>` under
    /// `"_value"`.
    #[must_use]
    pub fn as_dict(&self) -> Option<&[(GraphValue, GraphValue)]> {
        self.properties.get("_value").and_then(GraphValue::as_dict)
    }
}

/// Arena-backed CLIXML object graph preserving `<Ref>` shared identity and
/// cycles.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ClixmlGraph {
    roots: Vec<GraphValue>,
    nodes: Vec<GraphObject>,
}

impl ClixmlGraph {
    /// Create an empty CLIXML graph with no roots and no object nodes.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Allocate a [`GraphObject`] in the arena and return its [`NodeId`].
    pub fn add_object(&mut self, obj: GraphObject) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(obj);
        id
    }

    /// Append a top-level root value (for example `GraphValue::Ref(id)` or a
    /// scalar).
    pub fn add_root(&mut self, value: impl Into<GraphValue>) {
        self.roots.push(value.into());
    }

    /// Top-level values decoded from (or to be encoded into) the CLIXML
    /// document.
    #[must_use]
    pub fn roots(&self) -> &[GraphValue] {
        &self.roots
    }

    /// All [`GraphObject`] nodes allocated in the arena, indexed by
    /// [`NodeId::index`].
    #[must_use]
    pub fn nodes(&self) -> &[GraphObject] {
        &self.nodes
    }

    /// Look up a [`GraphObject`] by its [`NodeId`].
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<&GraphObject> {
        self.nodes.get(id.0)
    }

    /// Mutably look up a [`GraphObject`] by its [`NodeId`] — useful for wiring
    /// cyclic edges after allocating the participating nodes.
    #[must_use]
    pub fn get_mut(&mut self, id: NodeId) -> Option<&mut GraphObject> {
        self.nodes.get_mut(id.0)
    }

    /// Resolve a [`GraphValue::Ref`] to its [`GraphObject`] node, returning
    /// `None` for non-reference values or out-of-bounds [`NodeId`]s.
    #[must_use]
    pub fn resolve(&self, value: &GraphValue) -> Option<&GraphObject> {
        value.as_ref().and_then(|id| self.get(id))
    }

    /// Number of object nodes stored in the arena.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    /// True when the graph has neither roots nor object nodes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty() && self.nodes.is_empty()
    }

    /// Serialize this graph to CLIXML, emitting `<Ref RefId="…"/>` for shared
    /// and cyclic [`NodeId`] edges and `<TNRef RefId="…"/>` for repeated type
    /// name hierarchies.
    #[must_use]
    pub fn to_clixml(&self) -> String {
        to_clixml_graph(self)
    }

    /// Count how many [`GraphValue::Ref`] edges point to `target` across all
    /// roots and all arena object nodes (including unreachable nodes).
    #[must_use]
    pub fn ref_count(&self, target: NodeId) -> usize {
        let mut count = 0usize;
        let mut stack: Vec<&GraphValue> = self.roots.iter().collect();
        for node in &self.nodes {
            stack.extend(node.properties.values());
        }
        while let Some(val) = stack.pop() {
            match val {
                GraphValue::Ref(id) if *id == target => {
                    count = count.saturating_add(1);
                }
                GraphValue::List(items) => stack.extend(items.iter()),
                GraphValue::Dict(entries) => {
                    for (k, v) in entries {
                        stack.push(k);
                        stack.push(v);
                    }
                }
                _ => {}
            }
        }
        count
    }

    /// True if any [`NodeId`] is referenced by two or more [`GraphValue::Ref`]
    /// edges across all roots and all arena nodes (including DAG diamonds and
    /// reachable cycles; note that a standalone unreachable cycle has
    /// `has_cycles() == true` with incoming edge count 1 per node).
    #[must_use]
    pub fn has_shared_refs(&self) -> bool {
        let mut counts = vec![0usize; self.nodes.len()];
        let mut stack: Vec<&GraphValue> = self.roots.iter().collect();
        for node in &self.nodes {
            stack.extend(node.properties.values());
        }
        while let Some(val) = stack.pop() {
            match val {
                GraphValue::Ref(id) => {
                    if let Some(slot) = counts.get_mut(id.0) {
                        *slot = slot.saturating_add(1);
                        if *slot >= 2 {
                            return true;
                        }
                    }
                }
                GraphValue::List(items) => stack.extend(items.iter()),
                GraphValue::Dict(entries) => {
                    for (k, v) in entries {
                        stack.push(k);
                        stack.push(v);
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// True if any node in the arena participates in a directed cycle
    /// (`A -> … -> A`), including unreachable cycles.
    ///
    /// Note that [`to_clixml_graph`] and [`Self::to_ps_values`] traverse only
    /// nodes reachable from [`Self::roots`]. Iterative 3-color DFS — immune to
    /// stack overflow on arbitrarily deep graphs.
    #[must_use]
    pub fn has_cycles(&self) -> bool {
        enum Step {
            Enter(usize),
            Exit(usize),
        }
        // 0 = unvisited (White), 1 = on current path (Gray), 2 = finished (Black).
        let mut color = vec![0u8; self.nodes.len()];
        let mut dfs: Vec<Step> = Vec::new();
        for start in 0..self.nodes.len() {
            if color.get(start).copied() != Some(0) {
                continue;
            }
            dfs.push(Step::Enter(start));
            while let Some(step) = dfs.pop() {
                match step {
                    Step::Enter(idx) => {
                        if color.get(idx).copied() != Some(0) {
                            continue;
                        }
                        if let Some(slot) = color.get_mut(idx) {
                            *slot = 1;
                        }
                        dfs.push(Step::Exit(idx));
                        if let Some(node) = self.nodes.get(idx) {
                            let mut val_stack: Vec<&GraphValue> =
                                node.properties.values().collect();
                            while let Some(v) = val_stack.pop() {
                                match v {
                                    GraphValue::Ref(target) => match color.get(target.0).copied() {
                                        Some(1) => return true,
                                        Some(0) => dfs.push(Step::Enter(target.0)),
                                        _ => {}
                                    },
                                    GraphValue::List(items) => val_stack.extend(items.iter()),
                                    GraphValue::Dict(entries) => {
                                        for (k, val) in entries {
                                            val_stack.push(k);
                                            val_stack.push(val);
                                        }
                                    }
                                    _ => {}
                                }
                            }
                        }
                    }
                    Step::Exit(idx) => {
                        if let Some(slot) = color.get_mut(idx) {
                            *slot = 2;
                        }
                    }
                }
            }
        }
        false
    }

    /// Build a [`ClixmlGraph`] from a single [`PsValue`] tree.
    #[must_use]
    pub fn from_ps_value(value: &PsValue) -> Self {
        Self::from_ps_values(std::slice::from_ref(value))
    }

    /// Build a [`ClixmlGraph`] from one or more [`PsValue`] trees.
    ///
    /// Every [`PsValue::Object`] becomes a [`GraphObject`] node referenced via
    /// [`GraphValue::Ref`]; callers can then wire shared or cyclic edges with
    /// [`Self::get_mut`] and encode via [`to_clixml_graph`].
    #[must_use]
    pub fn from_ps_values(values: &[PsValue]) -> Self {
        let mut graph = Self::new();
        for value in values {
            let root = lift_ps_value(&mut graph, value);
            graph.roots.push(root);
        }
        graph
    }

    /// Materialize an acyclic [`ClixmlGraph`] into owned [`PsValue`] trees
    /// under [`DEFAULT_MAX_DECODED_SIZE`] (1 GiB) and [`MAX_NESTING_DEPTH`].
    ///
    /// Because a small DAG diamond graph can expand exponentially when copied
    /// into trees (up to `DEFAULT_MAX_DECODED_SIZE`), prefer
    /// [`Self::to_ps_values_with_limit`] with a tighter cap when materializing
    /// graphs parsed from untrusted servers.
    ///
    /// Returns [`PsrpError::Clixml`] if the graph contains a cycle reachable
    /// from its roots, nests deeper than [`MAX_NESTING_DEPTH`], or expands
    /// beyond [`DEFAULT_MAX_DECODED_SIZE`].
    pub fn to_ps_values(&self) -> Result<Vec<PsValue>> {
        self.to_ps_values_with_limit(DEFAULT_MAX_DECODED_SIZE)
    }

    /// Like [`Self::to_ps_values`], enforcing an explicit byte budget
    /// `max_decoded_bytes` **before** allocations against exponential DAG
    /// expansion.
    pub fn to_ps_values_with_limit(&self, max_decoded_bytes: usize) -> Result<Vec<PsValue>> {
        let mut budget = MaterializeBudget {
            used: 0,
            limit: weight_of_len(max_decoded_bytes),
        };
        budget.ensure_fits(weight_of_len(self.roots.len()).saturating_mul(ps_node_size()))?;
        let mut visiting = HashSet::new();
        let mut out = Vec::with_capacity(self.roots.len());
        for root in &self.roots {
            out.push(self.materialize_value(root, 0, &mut visiting, &mut budget)?);
        }
        Ok(out)
    }

    fn materialize_value(
        &self,
        val: &GraphValue,
        depth: u32,
        visiting: &mut HashSet<NodeId>,
        budget: &mut MaterializeBudget,
    ) -> Result<PsValue> {
        match val {
            GraphValue::List(items) => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(nesting_depth_error());
                }
                budget.charge(ps_node_size())?;
                budget.ensure_fits(weight_of_len(items.len()).saturating_mul(ps_node_size()))?;
                let next_depth = depth.saturating_add(1);
                let mut vec = Vec::with_capacity(items.len());
                for item in items {
                    vec.push(self.materialize_value(item, next_depth, visiting, budget)?);
                }
                return Ok(PsValue::List(vec));
            }
            GraphValue::Dict(entries) => {
                if depth >= MAX_NESTING_DEPTH {
                    return Err(nesting_depth_error());
                }
                budget.charge(ps_node_size())?;
                let min_entry = ps_node_size().saturating_mul(2);
                budget.ensure_fits(weight_of_len(entries.len()).saturating_mul(min_entry))?;
                let next_depth = depth.saturating_add(1);
                let mut vec = Vec::with_capacity(entries.len());
                for (k, v) in entries {
                    let mk = self.materialize_value(k, next_depth, visiting, budget)?;
                    let mv = self.materialize_value(v, next_depth, visiting, budget)?;
                    vec.push((mk, mv));
                }
                return Ok(PsValue::Dict(vec));
            }
            GraphValue::Ref(id) => {
                let Some(node) = self.get(*id) else {
                    budget.charge(ps_node_size())?;
                    return Ok(PsValue::Null);
                };
                if depth >= MAX_NESTING_DEPTH {
                    return Err(nesting_depth_error());
                }
                if !visiting.insert(*id) {
                    return Err(PsrpError::clixml(format!(
                        "CLIXML graph contains a cycle at node {}",
                        id.index()
                    )));
                }
                let res = self.materialize_object(node, depth, visiting, budget);
                visiting.remove(id);
                return res;
            }
            _ => {}
        }

        // Charge scalar payload weight BEFORE cloning heap strings/bytes.
        budget.charge(ps_scalar_own_size(val))?;
        Ok(match val {
            GraphValue::Null => PsValue::Null,
            GraphValue::Bool(v) => PsValue::Bool(*v),
            GraphValue::I8(v) => PsValue::I8(*v),
            GraphValue::U8(v) => PsValue::U8(*v),
            GraphValue::I16(v) => PsValue::I16(*v),
            GraphValue::U16(v) => PsValue::U16(*v),
            GraphValue::I32(v) => PsValue::I32(*v),
            GraphValue::U32(v) => PsValue::U32(*v),
            GraphValue::I64(v) => PsValue::I64(*v),
            GraphValue::U64(v) => PsValue::U64(*v),
            GraphValue::F32(v) => PsValue::F32(*v),
            GraphValue::Double(v) => PsValue::Double(*v),
            GraphValue::Decimal(s) => PsValue::Decimal(s.clone()),
            GraphValue::Char(c) => PsValue::Char(*c),
            GraphValue::String(s) => PsValue::String(s.clone()),
            GraphValue::Bytes(b) => PsValue::Bytes(b.clone()),
            GraphValue::DateTime(s) => PsValue::DateTime(s.clone()),
            GraphValue::Duration(s) => PsValue::Duration(s.clone()),
            GraphValue::Guid(g) => PsValue::Guid(*g),
            GraphValue::Version(s) => PsValue::Version(s.clone()),
            GraphValue::Uri(s) => PsValue::Uri(s.clone()),
            GraphValue::Xml(s) => PsValue::Xml(s.clone()),
            GraphValue::ScriptBlock(s) => PsValue::ScriptBlock(s.clone()),
            GraphValue::SecureString(s) => PsValue::SecureString(s.clone()),
            GraphValue::List(_) | GraphValue::Dict(_) | GraphValue::Ref(_) => PsValue::Null,
        })
    }

    fn materialize_object(
        &self,
        node: &GraphObject,
        depth: u32,
        visiting: &mut HashSet<NodeId>,
        budget: &mut MaterializeBudget,
    ) -> Result<PsValue> {
        let to_string_len = node.to_string.as_ref().map_or(0, String::len);
        budget.charge(
            ps_node_size()
                .saturating_add(weight_of_len(to_string_len))
                .saturating_add(type_names_size(&node.type_names)),
        )?;
        let min_prop = entry_size("").saturating_add(ps_node_size());
        budget.ensure_fits(weight_of_len(node.properties.len()).saturating_mul(min_prop))?;
        let next_depth = depth.saturating_add(1);
        let mut obj = PsObject {
            properties: IndexMap::with_capacity(node.properties.len()),
            type_names: node.type_names.clone(),
            to_string: node.to_string.clone(),
        };
        for (k, v) in &node.properties {
            budget.charge(entry_size(k))?;
            // An `<Obj><LST>` / `<Obj><DCT>` wrapper stores the embedded
            // container under `"_value"`: do not charge two depth levels for
            // one XML `<Obj>` container so parity with `parse_clixml` holds.
            let child_depth =
                if k == "_value" && matches!(v, GraphValue::List(_) | GraphValue::Dict(_)) {
                    depth
                } else {
                    next_depth
                };
            let mv = self.materialize_value(v, child_depth, visiting, budget)?;
            obj.properties.insert(k.clone(), mv);
        }
        Ok(PsValue::Object(obj))
    }
}

fn ps_scalar_own_size(val: &GraphValue) -> u64 {
    let payload = match val {
        GraphValue::String(s)
        | GraphValue::Decimal(s)
        | GraphValue::DateTime(s)
        | GraphValue::Duration(s)
        | GraphValue::Version(s)
        | GraphValue::Uri(s)
        | GraphValue::Xml(s)
        | GraphValue::ScriptBlock(s)
        | GraphValue::SecureString(s) => s.len(),
        GraphValue::Bytes(b) => b.len(),
        _ => 0,
    };
    ps_node_size().saturating_add(weight_of_len(payload))
}

struct MaterializeBudget {
    used: u64,
    limit: u64,
}

impl MaterializeBudget {
    fn ensure_fits(&self, min_bytes: u64) -> Result<()> {
        if self.used.saturating_add(min_bytes) > self.limit {
            return Err(PsrpError::clixml(format!(
                "CLIXML graph materialization exceeds the {}-byte limit",
                self.limit
            )));
        }
        Ok(())
    }

    fn charge(&mut self, bytes: u64) -> Result<()> {
        let next = self.used.saturating_add(bytes);
        if next > self.limit {
            return Err(PsrpError::clixml(format!(
                "CLIXML graph materialization exceeds the {}-byte limit",
                self.limit
            )));
        }
        self.used = next;
        Ok(())
    }
}

/// Iteratively lift a [`PsValue`] tree into `graph`.
fn lift_ps_value(graph: &mut ClixmlGraph, root: &PsValue) -> GraphValue {
    enum LiftFrame<'a> {
        Visit(&'a PsValue),
        FinishList {
            len: usize,
        },
        FinishDict {
            len: usize,
        },
        FinishObject {
            node_id: NodeId,
            keys: Vec<String>,
            type_names: Vec<String>,
            to_string: Option<String>,
        },
    }

    let mut work: Vec<LiftFrame<'_>> = vec![LiftFrame::Visit(root)];
    let mut results: Vec<GraphValue> = Vec::new();

    while let Some(frame) = work.pop() {
        match frame {
            LiftFrame::Visit(val) => match val {
                PsValue::Null => results.push(GraphValue::Null),
                PsValue::Bool(v) => results.push(GraphValue::Bool(*v)),
                PsValue::I8(v) => results.push(GraphValue::I8(*v)),
                PsValue::U8(v) => results.push(GraphValue::U8(*v)),
                PsValue::I16(v) => results.push(GraphValue::I16(*v)),
                PsValue::U16(v) => results.push(GraphValue::U16(*v)),
                PsValue::I32(v) => results.push(GraphValue::I32(*v)),
                PsValue::U32(v) => results.push(GraphValue::U32(*v)),
                PsValue::I64(v) => results.push(GraphValue::I64(*v)),
                PsValue::U64(v) => results.push(GraphValue::U64(*v)),
                PsValue::F32(v) => results.push(GraphValue::F32(*v)),
                PsValue::Double(v) => results.push(GraphValue::Double(*v)),
                PsValue::Decimal(s) => results.push(GraphValue::Decimal(s.clone())),
                PsValue::Char(c) => results.push(GraphValue::Char(*c)),
                PsValue::String(s) => results.push(GraphValue::String(s.clone())),
                PsValue::Bytes(b) => results.push(GraphValue::Bytes(b.clone())),
                PsValue::DateTime(s) => results.push(GraphValue::DateTime(s.clone())),
                PsValue::Duration(s) => results.push(GraphValue::Duration(s.clone())),
                PsValue::Guid(g) => results.push(GraphValue::Guid(*g)),
                PsValue::Version(s) => results.push(GraphValue::Version(s.clone())),
                PsValue::Uri(s) => results.push(GraphValue::Uri(s.clone())),
                PsValue::Xml(s) => results.push(GraphValue::Xml(s.clone())),
                PsValue::ScriptBlock(s) => results.push(GraphValue::ScriptBlock(s.clone())),
                PsValue::SecureString(s) => results.push(GraphValue::SecureString(s.clone())),
                PsValue::List(items) => {
                    work.push(LiftFrame::FinishList { len: items.len() });
                    for item in items.iter().rev() {
                        work.push(LiftFrame::Visit(item));
                    }
                }
                PsValue::Dict(entries) => {
                    work.push(LiftFrame::FinishDict { len: entries.len() });
                    for (k, v) in entries.iter().rev() {
                        work.push(LiftFrame::Visit(v));
                        work.push(LiftFrame::Visit(k));
                    }
                }
                PsValue::Object(obj) => {
                    let node_id = graph.add_object(GraphObject::new());
                    let keys: Vec<String> = obj.properties.keys().cloned().collect();
                    work.push(LiftFrame::FinishObject {
                        node_id,
                        keys,
                        type_names: obj.type_names.clone(),
                        to_string: obj.to_string.clone(),
                    });
                    for v in obj.properties.values().rev() {
                        work.push(LiftFrame::Visit(v));
                    }
                }
            },
            LiftFrame::FinishList { len } => {
                let start = results.len().saturating_sub(len);
                let items: Vec<GraphValue> = results.drain(start..).collect();
                results.push(GraphValue::List(items));
            }
            LiftFrame::FinishDict { len } => {
                let total = len.saturating_mul(2);
                let start = results.len().saturating_sub(total);
                let mut entries = Vec::with_capacity(len);
                {
                    let mut flat = results.drain(start..);
                    while let (Some(k), Some(v)) = (flat.next(), flat.next()) {
                        entries.push((k, v));
                    }
                }
                results.push(GraphValue::Dict(entries));
            }
            LiftFrame::FinishObject {
                node_id,
                keys,
                type_names,
                to_string,
            } => {
                let start = results.len().saturating_sub(keys.len());
                let vals: Vec<GraphValue> = results.drain(start..).collect();
                let mut properties = IndexMap::with_capacity(keys.len());
                for (k, v) in keys.into_iter().zip(vals) {
                    properties.insert(k, v);
                }
                if let Some(slot) = graph.nodes.get_mut(node_id.0) {
                    *slot = GraphObject {
                        properties,
                        type_names,
                        to_string,
                    };
                }
                results.push(GraphValue::Ref(node_id));
            }
        }
    }

    results.pop().unwrap_or(GraphValue::Null)
}

// ============================================================================
// Graph Decoder
// ============================================================================

/// Parse a CLIXML document into a [`ClixmlGraph`], preserving `<Ref RefId="…"/>`
/// shared object identity and cycles under [`DEFAULT_MAX_DECODED_SIZE`] and
/// [`MAX_NESTING_DEPTH`].
pub fn parse_clixml_graph(xml: &str) -> Result<ClixmlGraph> {
    parse_clixml_graph_with_limit(xml, DEFAULT_MAX_DECODED_SIZE)
}

/// Like [`parse_clixml_graph`], with a caller-chosen decoded byte cap
/// `max_decoded_bytes`.
pub fn parse_clixml_graph_with_limit(xml: &str, max_decoded_bytes: usize) -> Result<ClixmlGraph> {
    let cleaned = xml.trim_start_matches('\u{FEFF}').trim_start();
    let mut reader = Reader::from_str(cleaned);
    reader.config_mut().trim_text(false);

    let mut state = GraphDecoderState {
        names_budget: type_names_budget(cleaned.len()),
        decoded_limit: weight_of_len(max_decoded_bytes),
        ..GraphDecoderState::default()
    };
    let mut roots: Vec<GraphValue> = Vec::new();

    loop {
        match read_xml_event(&mut reader)? {
            Event::Start(e) => {
                if e.name().as_ref() == "Objs" {
                    parse_graph_objs(&mut reader, &mut state, &mut roots)?;
                } else if let Some(val) = parse_graph_element(&mut reader, &e, &mut state)? {
                    roots.push(val);
                }
            }
            Event::Empty(e) => {
                if let Some(val) = parse_graph_empty(&e, &mut state)? {
                    roots.push(val);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(ClixmlGraph {
        roots,
        nodes: state.nodes,
    })
}

#[derive(Default)]
struct GraphDecoderState {
    nodes: Vec<GraphObject>,
    /// `RefId -> NodeId` table populated as `<Obj RefId="…">` opens so self-
    /// and mutual cycles resolve immediately.
    refs: HashMap<String, NodeId>,
    /// `<TN RefId="…">` type-name lists for `<TNRef>`.
    type_names: HashMap<String, Vec<String>>,
    names_expanded: u64,
    names_budget: u64,
    depth: u32,
    decoded: u64,
    decoded_limit: u64,
}

impl GraphDecoderState {
    fn charge_size(&mut self, bytes: u64) -> Result<()> {
        let next = self.decoded.saturating_add(bytes);
        if next > self.decoded_limit {
            return Err(PsrpError::clixml(format!(
                "CLIXML graph decodes to more than the {}-byte limit",
                self.decoded_limit
            )));
        }
        self.decoded = next;
        Ok(())
    }

    fn charge_names(&mut self, weight: u64) -> Result<()> {
        let next = self.names_expanded.saturating_add(weight);
        if next > self.names_budget {
            return Err(PsrpError::clixml(format!(
                "CLIXML <TNRef> expansion exceeds {}",
                self.names_budget
            )));
        }
        self.names_expanded = next;
        Ok(())
    }

    fn text_budget(&self) -> TextBudget {
        TextBudget {
            remaining: self.decoded_limit.saturating_sub(self.decoded),
            limit: self.decoded_limit,
        }
    }
}

fn graph_value_size() -> u64 {
    weight_of_len(std::mem::size_of::<GraphValue>())
}

fn graph_object_size() -> u64 {
    weight_of_len(std::mem::size_of::<GraphObject>())
}

fn graph_own_size(v: &GraphValue) -> u64 {
    let payload = match v {
        GraphValue::String(s)
        | GraphValue::Decimal(s)
        | GraphValue::DateTime(s)
        | GraphValue::Duration(s)
        | GraphValue::Version(s)
        | GraphValue::Uri(s)
        | GraphValue::Xml(s)
        | GraphValue::ScriptBlock(s)
        | GraphValue::SecureString(s) => s.len(),
        GraphValue::Bytes(b) => b.len(),
        _ => 0,
    };
    graph_value_size().saturating_add(weight_of_len(payload))
}

fn scalar_ps_to_graph(v: PsValue) -> GraphValue {
    match v {
        PsValue::Null => GraphValue::Null,
        PsValue::Bool(v) => GraphValue::Bool(v),
        PsValue::I8(v) => GraphValue::I8(v),
        PsValue::U8(v) => GraphValue::U8(v),
        PsValue::I16(v) => GraphValue::I16(v),
        PsValue::U16(v) => GraphValue::U16(v),
        PsValue::I32(v) => GraphValue::I32(v),
        PsValue::U32(v) => GraphValue::U32(v),
        PsValue::I64(v) => GraphValue::I64(v),
        PsValue::U64(v) => GraphValue::U64(v),
        PsValue::F32(v) => GraphValue::F32(v),
        PsValue::Double(v) => GraphValue::Double(v),
        PsValue::Decimal(s) => GraphValue::Decimal(s),
        PsValue::Char(c) => GraphValue::Char(c),
        PsValue::String(s) => GraphValue::String(s),
        PsValue::Bytes(b) => GraphValue::Bytes(b),
        PsValue::DateTime(s) => GraphValue::DateTime(s),
        PsValue::Duration(s) => GraphValue::Duration(s),
        PsValue::Guid(g) => GraphValue::Guid(g),
        PsValue::Version(s) => GraphValue::Version(s),
        PsValue::Uri(s) => GraphValue::Uri(s),
        PsValue::Xml(s) => GraphValue::Xml(s),
        PsValue::ScriptBlock(s) => GraphValue::ScriptBlock(s),
        PsValue::SecureString(s) => GraphValue::SecureString(s),
        PsValue::List(_) | PsValue::Dict(_) | PsValue::Object(_) => GraphValue::Null,
    }
}

fn parse_graph_objs(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
    out: &mut Vec<GraphValue>,
) -> Result<()> {
    if state.depth >= MAX_NESTING_DEPTH {
        return Err(nesting_depth_error());
    }
    state.depth = state.depth.saturating_add(1);
    let res = parse_graph_objs_inner(reader, state, out);
    state.depth = state.depth.saturating_sub(1);
    res
}

#[inline(never)]
fn parse_graph_objs_inner(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
    out: &mut Vec<GraphValue>,
) -> Result<()> {
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) => {
                if e.name().as_ref() == "Objs" {
                    parse_graph_objs(reader, state, out)?;
                } else if let Some(val) = parse_graph_element(reader, &e, state)? {
                    out.push(val);
                }
            }
            Event::Empty(e) => {
                if let Some(val) = parse_graph_empty(&e, state)? {
                    out.push(val);
                }
            }
            Event::End(e) if e.name().as_ref() == "Objs" => break,
            Event::Eof => return Err(eof_error("EOF inside <Objs>")),
            _ => {}
        }
    }
    Ok(())
}

#[inline(never)]
fn resolve_graph_ref(e: &BytesStart, state: &mut GraphDecoderState) -> Result<GraphValue> {
    state.charge_size(graph_value_size())?;
    let Some(id) = ref_id_attr(e)? else {
        return Ok(GraphValue::Null);
    };
    Ok(state
        .refs
        .get(&id)
        .copied()
        .map_or(GraphValue::Null, GraphValue::Ref))
}

#[inline(never)]
fn reserve_graph_node(ref_id: Option<String>, state: &mut GraphDecoderState) -> Result<NodeId> {
    state.charge_size(graph_object_size().saturating_add(graph_value_size()))?;
    let node_id = NodeId(state.nodes.len());
    state.nodes.push(GraphObject::new());
    if let Some(rid) = ref_id {
        state.charge_size(entry_size(&rid))?;
        state.refs.insert(rid, node_id);
    }
    Ok(node_id)
}

#[inline(never)]
fn parse_graph_empty_obj(
    e: &BytesStart,
    state: &mut GraphDecoderState,
) -> Result<Option<GraphValue>> {
    if state.depth >= MAX_NESTING_DEPTH {
        return Err(nesting_depth_error());
    }
    let ref_id = ref_id_attr(e)?;
    let node_id = reserve_graph_node(ref_id, state)?;
    Ok(Some(GraphValue::Ref(node_id)))
}

#[inline(never)]
fn parse_graph_empty(e: &BytesStart, state: &mut GraphDecoderState) -> Result<Option<GraphValue>> {
    if state.depth >= MAX_NESTING_DEPTH {
        return Err(nesting_depth_error());
    }
    let val = match e.name().as_ref() {
        "Nil" => GraphValue::Null,
        "Ref" => return resolve_graph_ref(e, state).map(Some),
        "Obj" => return parse_graph_empty_obj(e, state),
        "S" => GraphValue::String(String::new()),
        "SBK" | "SCT" => GraphValue::ScriptBlock(String::new()),
        "BA" => GraphValue::Bytes(Vec::new()),
        "SS" => GraphValue::SecureString(String::new()),
        "XD" => GraphValue::Xml(String::new()),
        "URI" => GraphValue::Uri(String::new()),
        "Version" => GraphValue::Version(String::new()),
        "DT" => GraphValue::DateTime(String::new()),
        "TS" => GraphValue::Duration(String::new()),
        _ => return Ok(None),
    };
    state.charge_size(graph_value_size())?;
    Ok(Some(val))
}

fn graph_or_null(slot: Option<GraphValue>, state: &mut GraphDecoderState) -> Result<GraphValue> {
    if let Some(v) = slot {
        return Ok(v);
    }
    state.charge_size(graph_value_size())?;
    Ok(GraphValue::Null)
}

#[inline(never)]
fn insert_graph_property(
    obj: &mut GraphObject,
    name: String,
    value: GraphValue,
    state: &mut GraphDecoderState,
) -> Result<()> {
    state.charge_size(entry_size(&name))?;
    obj.properties.insert(name, value);
    Ok(())
}

impl super::decode::TypeNameRefState for GraphDecoderState {
    fn type_names(&self) -> &HashMap<String, Vec<String>> {
        &self.type_names
    }
    fn charge_type_names(&mut self, weight: u64) -> Result<()> {
        self.charge_names(weight)
    }
    fn charge_decoded_size(&mut self, bytes: u64) -> Result<()> {
        self.charge_size(bytes)
    }
}

#[inline(never)]
fn apply_graph_type_names_ref(
    obj: &mut GraphObject,
    rid: Option<String>,
    state: &mut GraphDecoderState,
) -> Result<()> {
    super::decode::apply_type_names_ref_into(&mut obj.type_names, rid.as_deref(), state)
}

fn parse_graph_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    state: &mut GraphDecoderState,
) -> Result<Option<GraphValue>> {
    if state.depth >= MAX_NESTING_DEPTH {
        return Err(nesting_depth_error());
    }
    state.depth = state.depth.saturating_add(1);
    let result = match e.name().as_ref() {
        "Obj" => parse_graph_obj_element(reader, e, state),
        "Ref" => parse_graph_ref_element(reader, e, state),
        _ => parse_graph_scalar_element(reader, e, state),
    };
    state.depth = state.depth.saturating_sub(1);
    result
}

fn parse_graph_obj_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    state: &mut GraphDecoderState,
) -> Result<Option<GraphValue>> {
    let ref_id = ref_id_attr(e)?;
    let node_id = reserve_graph_node(ref_id, state)?;
    let obj = parse_graph_obj_body(reader, state)?;
    if let Some(slot) = state.nodes.get_mut(node_id.0) {
        *slot = obj;
    }
    Ok(Some(GraphValue::Ref(node_id)))
}

#[inline(never)]
fn parse_graph_ref_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    state: &mut GraphDecoderState,
) -> Result<Option<GraphValue>> {
    let val = resolve_graph_ref(e, state)?;
    skip_to_end(reader)?;
    Ok(Some(val))
}

#[inline(never)]
fn parse_graph_scalar_element(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    state: &mut GraphDecoderState,
) -> Result<Option<GraphValue>> {
    let Some(ps) = parse_scalar_element(reader, e, state.text_budget())? else {
        return Ok(None);
    };
    let gv = scalar_ps_to_graph(ps);
    state.charge_size(graph_own_size(&gv))?;
    Ok(Some(gv))
}

#[inline(never)]
fn parse_graph_obj_tn(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    obj: &mut GraphObject,
    state: &mut GraphDecoderState,
) -> Result<()> {
    let rid = ref_id_attr(e)?;
    let names = parse_type_names_bounded(reader, &mut state.decoded, state.decoded_limit)?;
    if let Some(rid) = rid {
        let size = type_names_size(&names);
        state.charge_size(size.saturating_add(entry_size(&rid)))?;
        state.type_names.insert(rid, names.clone());
    }
    obj.type_names = names;
    Ok(())
}

#[inline(never)]
fn parse_graph_obj_tn_ref(
    reader: &mut Reader<&[u8]>,
    e: &BytesStart,
    obj: &mut GraphObject,
    state: &mut GraphDecoderState,
) -> Result<()> {
    let rid = ref_id_attr(e)?;
    skip_to_end(reader)?;
    apply_graph_type_names_ref(obj, rid, state)
}

#[inline(never)]
fn parse_graph_obj_to_string(
    reader: &mut Reader<&[u8]>,
    obj: &mut GraphObject,
    state: &mut GraphDecoderState,
) -> Result<()> {
    let text = read_text_bounded(reader, "ToString", state.text_budget())?;
    state.charge_size(weight_of_len(text.len()))?;
    obj.to_string = Some(text);
    Ok(())
}

#[inline(never)]
fn parse_graph_obj_empty(
    e: &BytesStart,
    obj: &mut GraphObject,
    embedded: &mut Option<GraphValue>,
    state: &mut GraphDecoderState,
) -> Result<()> {
    match e.name().as_ref() {
        "TNRef" => {
            let rid = ref_id_attr(e)?;
            apply_graph_type_names_ref(obj, rid, state)?;
        }
        "ToString" => {
            obj.to_string = Some(String::new());
        }
        "LST" | "IE" | "QUE" | "STK" => {
            state.charge_size(graph_value_size())?;
            *embedded = Some(GraphValue::List(Vec::new()));
        }
        "DCT" => {
            state.charge_size(graph_value_size())?;
            *embedded = Some(GraphValue::Dict(Vec::new()));
        }
        "Nil" => {}
        _ => {
            if let Some(val) = parse_graph_empty(e, state)? {
                embedded.get_or_insert(val);
            }
        }
    }
    Ok(())
}

#[inline(never)]
fn finalize_graph_obj_embedded(
    obj: &mut GraphObject,
    embedded: Option<GraphValue>,
    state: &mut GraphDecoderState,
) -> Result<()> {
    if let Some(val) = embedded
        && !obj.properties.contains_key("_value")
    {
        insert_graph_property(obj, "_value".into(), val, state)?;
    }
    Ok(())
}

fn parse_graph_obj_body(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
) -> Result<GraphObject> {
    let mut obj = GraphObject::new();
    let mut embedded: Option<GraphValue> = None;
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) => match e.name().as_ref() {
                tag @ ("MS" | "Props") => parse_graph_member_set(reader, state, &mut obj, tag)?,
                "TN" => parse_graph_obj_tn(reader, &e, &mut obj, state)?,
                "TNRef" => parse_graph_obj_tn_ref(reader, &e, &mut obj, state)?,
                "ToString" => parse_graph_obj_to_string(reader, &mut obj, state)?,
                tag @ ("LST" | "IE" | "QUE" | "STK") => {
                    let items = parse_graph_list(reader, state, tag)?;
                    state.charge_size(graph_value_size())?;
                    embedded = Some(GraphValue::List(items));
                }
                "DCT" => {
                    let entries = parse_graph_dict(reader, state)?;
                    state.charge_size(graph_value_size())?;
                    embedded = Some(GraphValue::Dict(entries));
                }
                _ => {
                    if let Some(val) = parse_graph_element(reader, &e, state)? {
                        embedded.get_or_insert(val);
                    }
                }
            },
            Event::Empty(e) => parse_graph_obj_empty(&e, &mut obj, &mut embedded, state)?,
            Event::End(e) if e.name().as_ref() == "Obj" => break,
            Event::Eof => return Err(eof_error("unexpected EOF inside <Obj>")),
            _ => {}
        }
    }
    finalize_graph_obj_embedded(&mut obj, embedded, state)?;
    Ok(obj)
}

#[inline(never)]
fn parse_graph_member_set_empty(
    e: &BytesStart,
    state: &mut GraphDecoderState,
    obj: &mut GraphObject,
) -> Result<()> {
    if e.name().as_ref() == "Nil" {
        if state.depth >= MAX_NESTING_DEPTH {
            return Err(nesting_depth_error());
        }
        if let Some(name) = name_attr(e)? {
            state.charge_size(graph_value_size())?;
            insert_graph_property(obj, name, GraphValue::Null, state)?;
        }
    } else if let Some(val) = parse_graph_empty(e, state)? {
        let name = name_attr(e)?.unwrap_or_default();
        insert_graph_property(obj, name, val, state)?;
    }
    Ok(())
}

fn parse_graph_member_set(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
    obj: &mut GraphObject,
    closing_tag: &str,
) -> Result<()> {
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) => {
                let name = name_attr(&e)?.unwrap_or_default();
                if let Some(val) = parse_graph_element(reader, &e, state)? {
                    insert_graph_property(obj, name, val, state)?;
                }
            }
            Event::Empty(e) => parse_graph_member_set_empty(&e, state, obj)?,
            Event::End(e) if e.name().as_ref() == closing_tag => break,
            Event::Eof => return Err(eof_error("EOF inside member set")),
            _ => {}
        }
    }
    Ok(())
}

fn parse_graph_list(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
    closing_tag: &str,
) -> Result<Vec<GraphValue>> {
    let mut items = Vec::new();
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) => {
                if let Some(val) = parse_graph_element(reader, &e, state)? {
                    items.push(val);
                }
            }
            Event::Empty(e) => {
                if let Some(val) = parse_graph_empty(&e, state)? {
                    items.push(val);
                }
            }
            Event::End(e) if e.name().as_ref() == closing_tag => break,
            Event::Eof => return Err(eof_error("EOF inside list")),
            _ => {}
        }
    }
    Ok(items)
}

fn parse_graph_dict(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
) -> Result<Vec<(GraphValue, GraphValue)>> {
    let mut entries = Vec::new();
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) if e.name().as_ref() == "En" => {
                let entry = parse_graph_dict_entry(reader, state)?;
                entries.push(entry);
            }
            Event::End(e) if e.name().as_ref() == "DCT" => break,
            Event::Eof => return Err(eof_error("EOF inside <DCT>")),
            _ => {}
        }
    }
    Ok(entries)
}

#[inline(never)]
fn parse_graph_dict_entry_empty(
    e: &BytesStart,
    state: &mut GraphDecoderState,
    key: &mut Option<GraphValue>,
    val: &mut Option<GraphValue>,
) -> Result<()> {
    if let Some(v) = parse_graph_empty(e, state)? {
        match name_attr(e)?.unwrap_or_default().as_str() {
            "Key" => *key = Some(v),
            "Value" => *val = Some(v),
            _ => {}
        }
    }
    Ok(())
}

fn parse_graph_dict_entry(
    reader: &mut Reader<&[u8]>,
    state: &mut GraphDecoderState,
) -> Result<(GraphValue, GraphValue)> {
    let mut key = None;
    let mut val = None;
    loop {
        match read_xml_event(reader)? {
            Event::Start(e) => {
                let name = name_attr(&e)?.unwrap_or_default();
                if let Some(v) = parse_graph_element(reader, &e, state)? {
                    match name.as_str() {
                        "Key" => key = Some(v),
                        "Value" => val = Some(v),
                        _ => {}
                    }
                }
            }
            Event::Empty(e) => parse_graph_dict_entry_empty(&e, state, &mut key, &mut val)?,
            Event::End(e) if e.name().as_ref() == "En" => break,
            Event::Eof => return Err(eof_error("EOF inside <En>")),
            _ => {}
        }
    }
    Ok((graph_or_null(key, state)?, graph_or_null(val, state)?))
}

// ============================================================================
// Iterative Cycle-Safe Graph Encoder
// ============================================================================

/// Serialize a [`ClixmlGraph`] into CLIXML (no `<Objs>` wrapper), emitting
/// `<Ref RefId="…"/>` for shared and cyclic [`NodeId`] edges and
/// `<TNRef RefId="…"/>` for repeated `<TN>` hierarchies.
///
/// Traverses only nodes reachable from [`ClixmlGraph::roots`], using an
/// explicit heap work stack (no recursion), so arbitrarily deep or cyclic
/// graphs never overflow the call stack. Note that a graph whose reachable
/// nesting depth exceeds [`MAX_NESTING_DEPTH`] (for example a programmatic
/// chain of >64 nodes, or an input whose overwritten properties re-root a deep
/// chain) encodes cleanly here, while [`parse_clixml_graph`] still enforces
/// [`MAX_NESTING_DEPTH`] on untrusted wire XML.
#[must_use]
pub fn to_clixml_graph(graph: &ClixmlGraph) -> String {
    enum EncodeTask<'a> {
        Value {
            value: &'a GraphValue,
            name: Option<&'a str>,
        },
        Literal(&'static str),
    }

    let obj_alloc = RefIdAllocator::new();
    let tn_alloc = RefIdAllocator::new();
    let mut emitted_nodes: HashMap<NodeId, u32> = HashMap::new();
    let mut emitted_tns: HashMap<&[String], u32> = HashMap::new();
    let mut out = String::new();

    let mut stack: Vec<EncodeTask<'_>> = graph
        .roots
        .iter()
        .rev()
        .map(|value| EncodeTask::Value { value, name: None })
        .collect();

    while let Some(task) = stack.pop() {
        match task {
            EncodeTask::Literal(lit) => out.push_str(lit),
            EncodeTask::Value { value, name } => match value {
                GraphValue::Null => write_simple(&mut out, "Nil", "", name, true),
                GraphValue::Bool(b) => {
                    write_simple(
                        &mut out,
                        "B",
                        if *b { "true" } else { "false" },
                        name,
                        false,
                    );
                }
                GraphValue::I8(v) => write_simple(&mut out, "SB", &v.to_string(), name, false),
                GraphValue::U8(v) => write_simple(&mut out, "By", &v.to_string(), name, false),
                GraphValue::I16(v) => write_simple(&mut out, "I16", &v.to_string(), name, false),
                GraphValue::U16(v) => write_simple(&mut out, "U16", &v.to_string(), name, false),
                GraphValue::I32(v) => write_simple(&mut out, "I32", &v.to_string(), name, false),
                GraphValue::U32(v) => write_simple(&mut out, "U32", &v.to_string(), name, false),
                GraphValue::I64(v) => write_simple(&mut out, "I64", &v.to_string(), name, false),
                GraphValue::U64(v) => write_simple(&mut out, "U64", &v.to_string(), name, false),
                GraphValue::F32(v) => {
                    write_simple(&mut out, "Sg", &format_float(f64::from(*v)), name, false);
                }
                GraphValue::Double(v) => {
                    write_simple(&mut out, "Db", &format_float(*v), name, false);
                }
                GraphValue::Decimal(s) => write_simple(&mut out, "D", &escape(s), name, false),
                GraphValue::Char(c) => {
                    let unit = u16::try_from(u32::from(*c)).unwrap_or(0xFFFD);
                    write_simple(&mut out, "C", &unit.to_string(), name, false);
                }
                GraphValue::String(s) => write_simple(&mut out, "S", &escape(s), name, false),
                GraphValue::Bytes(b) => {
                    write_simple(&mut out, "BA", &base64_encode(b), name, false);
                }
                GraphValue::DateTime(s) => write_simple(&mut out, "DT", &escape(s), name, false),
                GraphValue::Duration(s) => write_simple(&mut out, "TS", &escape(s), name, false),
                GraphValue::Guid(g) => {
                    write_simple(&mut out, "G", &g.hyphenated().to_string(), name, false);
                }
                GraphValue::Version(s) => {
                    write_simple(&mut out, "Version", &escape(s), name, false);
                }
                GraphValue::Uri(s) => write_simple(&mut out, "URI", &escape(s), name, false),
                GraphValue::Xml(s) => write_simple(&mut out, "XD", &escape(s), name, false),
                GraphValue::ScriptBlock(s) => {
                    write_simple(&mut out, "SBK", &escape(s), name, false);
                }
                GraphValue::SecureString(s) => {
                    write_simple(&mut out, "SS", &escape(s), name, false);
                }
                GraphValue::List(items) => {
                    write_open_obj(&mut out, name, obj_alloc.next());
                    out.push_str("<LST>");
                    stack.push(EncodeTask::Literal("</LST></Obj>"));
                    for item in items.iter().rev() {
                        stack.push(EncodeTask::Value {
                            value: item,
                            name: None,
                        });
                    }
                }
                GraphValue::Dict(entries) => {
                    write_open_obj(&mut out, name, obj_alloc.next());
                    out.push_str("<DCT>");
                    stack.push(EncodeTask::Literal("</DCT></Obj>"));
                    for (k, v) in entries.iter().rev() {
                        stack.push(EncodeTask::Literal("</En>"));
                        stack.push(EncodeTask::Value {
                            value: v,
                            name: Some("Value"),
                        });
                        stack.push(EncodeTask::Value {
                            value: k,
                            name: Some("Key"),
                        });
                        stack.push(EncodeTask::Literal("<En>"));
                    }
                }
                GraphValue::Ref(node_id) => {
                    if let Some(&wire_id) = emitted_nodes.get(node_id) {
                        write_ref_tag(&mut out, name, wire_id);
                    } else if let Some(obj) = graph.get(*node_id) {
                        let wire_id = obj_alloc.next();
                        emitted_nodes.insert(*node_id, wire_id);
                        write_open_obj(&mut out, name, wire_id);
                        if !obj.type_names.is_empty() {
                            if let Some(&tn_id) = emitted_tns.get(obj.type_names.as_slice()) {
                                let _ = write!(out, "<TNRef RefId=\"{tn_id}\"/>");
                            } else {
                                let tn_id = tn_alloc.next();
                                emitted_tns.insert(obj.type_names.as_slice(), tn_id);
                                let _ = write!(out, "<TN RefId=\"{tn_id}\">");
                                for tn in &obj.type_names {
                                    out.push_str("<T>");
                                    out.push_str(&escape(tn));
                                    out.push_str("</T>");
                                }
                                out.push_str("</TN>");
                            }
                        }
                        if let Some(ts) = &obj.to_string {
                            out.push_str("<ToString>");
                            out.push_str(&escape(ts));
                            out.push_str("</ToString>");
                        }

                        // Push children in reverse emission order onto LIFO stack.
                        stack.push(EncodeTask::Literal("</Obj>"));
                        let has_other_props = obj.properties.keys().any(|k| k.as_str() != "_value");
                        if has_other_props {
                            stack.push(EncodeTask::Literal("</MS>"));
                            for (k, v) in obj
                                .properties
                                .iter()
                                .rev()
                                .filter(|(k, _)| k.as_str() != "_value")
                            {
                                stack.push(EncodeTask::Value {
                                    value: v,
                                    name: Some(k.as_str()),
                                });
                            }
                            stack.push(EncodeTask::Literal("<MS>"));
                        }
                        if let Some(embedded) = obj.properties.get("_value") {
                            match embedded {
                                GraphValue::List(items) => {
                                    stack.push(EncodeTask::Literal("</LST>"));
                                    for item in items.iter().rev() {
                                        stack.push(EncodeTask::Value {
                                            value: item,
                                            name: None,
                                        });
                                    }
                                    stack.push(EncodeTask::Literal("<LST>"));
                                }
                                GraphValue::Dict(entries) => {
                                    stack.push(EncodeTask::Literal("</DCT>"));
                                    for (k, v) in entries.iter().rev() {
                                        stack.push(EncodeTask::Literal("</En>"));
                                        stack.push(EncodeTask::Value {
                                            value: v,
                                            name: Some("Value"),
                                        });
                                        stack.push(EncodeTask::Value {
                                            value: k,
                                            name: Some("Key"),
                                        });
                                        stack.push(EncodeTask::Literal("<En>"));
                                    }
                                    stack.push(EncodeTask::Literal("<DCT>"));
                                }
                                other => {
                                    stack.push(EncodeTask::Value {
                                        value: other,
                                        name: None,
                                    });
                                }
                            }
                        }
                    } else {
                        // Dangling NodeId (for example from hand-edited serde input).
                        write_simple(&mut out, "Nil", "", name, true);
                    }
                }
            },
        }
    }

    out
}

fn write_open_obj(out: &mut String, name: Option<&str>, id: u32) {
    match name {
        Some(n) => {
            out.push_str("<Obj N=\"");
            out.push_str(&escape_attr(n));
            let _ = write!(out, "\" RefId=\"{id}\">");
        }
        None => {
            let _ = write!(out, "<Obj RefId=\"{id}\">");
        }
    }
}

fn write_ref_tag(out: &mut String, name: Option<&str>, id: u32) {
    match name {
        Some(n) => {
            out.push_str("<Ref N=\"");
            out.push_str(&escape_attr(n));
            let _ = write!(out, "\" RefId=\"{id}\"/>");
        }
        None => {
            let _ = write!(out, "<Ref RefId=\"{id}\"/>");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clixml::decode::parse_clixml;

    #[test]
    fn shared_dag_diamond_preserves_identity_and_roundtrips_to_fixed_point() {
        let xml = concat!(
            r#"<Obj RefId="0"><LST>"#,
            r#"<Obj RefId="1"><MS><S N="Name">shared</S><I32 N="Id">7</I32></MS></Obj>"#,
            r#"<Ref RefId="1"/>"#,
            r#"</LST></Obj>"#,
        );
        let graph = parse_clixml_graph(xml).unwrap();
        assert_eq!(graph.roots().len(), 1);
        assert_eq!(graph.node_count(), 2);
        assert!(!graph.has_cycles());
        assert!(graph.has_shared_refs());

        let root_id = graph.roots()[0].as_ref().unwrap();
        let list = graph.get(root_id).unwrap().as_list().unwrap();
        assert_eq!(list.len(), 2);
        let first = list[0].as_ref().unwrap();
        let second = list[1].as_ref().unwrap();
        assert_eq!(first, second, "both list entries must share one NodeId");
        assert_eq!(graph.ref_count(first), 2);
        assert_eq!(
            graph
                .get(first)
                .unwrap()
                .get("Name")
                .and_then(GraphValue::as_str),
            Some("shared")
        );

        // Re-encoding MUST emit `<Ref RefId="1"/>` and reach a fixed point!
        let encoded = to_clixml_graph(&graph);
        assert!(encoded.contains(r#"<Ref RefId="1"/>"#), "{encoded}");
        let again = parse_clixml_graph(&encoded).unwrap();
        assert_eq!(again, graph);
        assert_eq!(to_clixml_graph(&again), encoded);

        // Plain `parse_clixml` also decodes our emitted `<Ref>` identically.
        let flat = parse_clixml(&encoded).unwrap();
        let materialized = graph.to_ps_values().unwrap();
        assert_eq!(flat, materialized);
    }

    #[test]
    fn self_cycle_and_mutual_cycle_roundtrip_without_stack_overflow() {
        // Direct self-cycle: node 0 references itself via "Self".
        let self_xml =
            r#"<Obj RefId="0"><MS><S N="Name">loop</S><Ref N="Self" RefId="0"/></MS></Obj>"#;
        let g = parse_clixml_graph(self_xml).unwrap();
        assert!(g.has_cycles());
        assert!(g.has_shared_refs());
        let id0 = g.roots()[0].as_ref().unwrap();
        assert_eq!(
            g.get(id0).unwrap().get("Self").and_then(GraphValue::as_ref),
            Some(id0)
        );
        assert_eq!(g.ref_count(id0), 2);

        let reencoded = g.to_clixml();
        assert!(
            reencoded.contains(r#"<Ref N="Self" RefId="0"/>"#),
            "{reencoded}"
        );
        assert_eq!(parse_clixml_graph(&reencoded).unwrap(), g);

        // Materializing a cyclic graph into PsValue fails cleanly with Clixml error.
        let err = g.to_ps_values().unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
        assert!(err.to_string().contains("cycle"), "{err}");

        // Mutual cycle constructed programmatically: A -> B -> A.
        let mut mutual = ClixmlGraph::new();
        let a = mutual.add_object(GraphObject::new().with("Name", "A"));
        let b = mutual.add_object(GraphObject::new().with("Name", "B").with("Parent", a));
        mutual
            .get_mut(a)
            .unwrap()
            .properties
            .insert("Child".into(), GraphValue::Ref(b));
        mutual.add_root(a);

        assert!(mutual.has_cycles());
        let wire = to_clixml_graph(&mutual);
        assert!(wire.contains(r#"<Ref N="Parent" RefId="0"/>"#), "{wire}");
        let parsed = parse_clixml_graph(&wire).unwrap();
        assert!(parsed.has_cycles());
        assert_eq!(parsed, mutual);
    }

    #[test]
    fn exponential_diamond_decodes_linearly_in_graph_and_caps_materialization() {
        // 25-level diamond: 2^25 = 33M materialized objects, but ONLY 26 nodes
        // and 50 edges in ClixmlGraph!
        let mut xml = String::from(r#"<Obj RefId="0"><MS><S N="Leaf">x</S></MS></Obj>"#);
        for i in 1..=25u32 {
            let prev = i - 1;
            let _ = write!(
                xml,
                r#"<Obj RefId="{i}"><MS><Ref N="L" RefId="{prev}"/><Ref N="R" RefId="{prev}"/></MS></Obj>"#
            );
        }
        let g = parse_clixml_graph_with_limit(&xml, 64 * 1024).unwrap();
        assert_eq!(g.node_count(), 26);
        assert!(!g.has_cycles());
        assert!(g.has_shared_refs());

        // Encoding is linear and preserves every <Ref>.
        let encoded = to_clixml_graph(&g);
        assert!(encoded.len() < 4096, "encoded len = {}", encoded.len());

        // Materializing into owned PsValue trees trips the byte budget cleanly
        // instead of allocating 2^25 copies!
        let err = g.to_ps_values_with_limit(64 * 1024).unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
    }

    #[test]
    fn repeated_type_names_deduplicate_via_tnref_and_enforce_tnref_budget() {
        let mut g = ClixmlGraph::new();
        let tn = ["Custom.Widget", "System.Object"];
        let n1 = g.add_object(
            GraphObject::new()
                .with_type_names(tn)
                .with_to_string("w1")
                .with("Id", 1i32),
        );
        let n2 = g.add_object(
            GraphObject::new()
                .with_type_names(tn)
                .with_to_string("w2")
                .with("Id", 2i32),
        );
        g.add_root(n1);
        g.add_root(n2);

        let xml = to_clixml_graph(&g);
        assert!(xml.contains(r#"<TN RefId="0">"#), "{xml}");
        assert!(xml.contains(r#"<TNRef RefId="0"/>"#), "{xml}");

        let roundtripped = parse_clixml_graph(&xml).unwrap();
        assert_eq!(roundtripped, g);

        // Hostile TNRef amplification must fail under the decoded byte limit.
        let mut hostile = String::from(r#"<Obj RefId="0"><TN RefId="0">"#);
        for _ in 0..500 {
            hostile.push_str("<T>VeryLongTypeName.Segment.Padding.0123456789</T>");
        }
        hostile.push_str("</TN></Obj>");
        for i in 1..=200 {
            let _ = write!(hostile, r#"<Obj RefId="{i}"><TNRef RefId="0"/></Obj>"#);
        }
        let err = parse_clixml_graph_with_limit(&hostile, 64 * 1024).unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
    }

    #[test]
    fn deep_chain_of_500_nodes_encodes_and_checks_cycles_without_stack_overflow() {
        let mut g = ClixmlGraph::new();
        let mut prev = g.add_object(GraphObject::new().with("End", true));
        for i in 0..500i32 {
            prev = g.add_object(GraphObject::new().with("Step", i).with("Next", prev));
        }
        g.add_root(prev);
        assert!(!g.has_cycles());
        assert!(!g.has_shared_refs());
        let xml = to_clixml_graph(&g);
        assert_ne!(xml, "");

        // `to_ps_values` enforces MAX_NESTING_DEPTH cleanly without overflowing stack.
        let err = g.to_ps_values().unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
    }

    #[test]
    fn all_primitives_and_containers_roundtrip_and_redact_secure_string() {
        let guid = Uuid::new_v4();
        let ps = PsValue::Object(
            PsObject::new()
                .with("Null", PsValue::Null)
                .with("Bool", PsValue::Bool(true))
                .with("I8", PsValue::I8(-5))
                .with("U8", PsValue::U8(200))
                .with("I16", PsValue::I16(-1000))
                .with("U16", PsValue::U16(60_000))
                .with("I32", PsValue::I32(-42))
                .with("U32", PsValue::U32(42))
                .with("I64", PsValue::I64(-9_000_000_000))
                .with("U64", PsValue::U64(9_000_000_000))
                .with("F32", PsValue::F32(1.5))
                .with("Db", PsValue::Double(2.75))
                .with("D", PsValue::Decimal("123.45".into()))
                .with("C", PsValue::Char('Z'))
                .with("S", PsValue::String("a&b\r\n_x0041_".into()))
                .with("BA", PsValue::Bytes(vec![1, 2, 3, 4]))
                .with("DT", PsValue::DateTime("2026-12-04T00:00:00Z".into()))
                .with("TS", PsValue::Duration("PT5S".into()))
                .with("G", PsValue::Guid(guid))
                .with("Ver", PsValue::Version("7.4.0".into()))
                .with("Uri", PsValue::Uri("https://example.invalid".into()))
                .with("Xml", PsValue::Xml("<a/>".into()))
                .with("Sbk", PsValue::ScriptBlock("Get-Date".into()))
                .with("SS", PsValue::SecureString("super-secret-value".into()))
                .with(
                    "List",
                    PsValue::List(vec![PsValue::I32(1), PsValue::String("two".into())]),
                )
                .with(
                    "Dict",
                    PsValue::Dict(vec![(PsValue::String("k".into()), PsValue::Bool(false))]),
                ),
        );

        let g = ClixmlGraph::from_ps_value(&ps);
        let debug = format!("{g:?}");
        assert!(
            !debug.contains("super-secret-value"),
            "Debug must redact SecureString: {debug}"
        );
        assert!(debug.contains("SecureString(<redacted>)"), "{debug}");

        let xml = to_clixml_graph(&g);
        let parsed = parse_clixml_graph(&xml).unwrap();
        let back = parsed.to_ps_values().unwrap();
        assert_eq!(back.len(), 1);
        let orig_props = ps.properties().unwrap();
        let back_props = back[0].properties().unwrap();
        for key in [
            "Null", "Bool", "I8", "U8", "I16", "U16", "I32", "U32", "I64", "U64", "F32", "Db", "D",
            "C", "S", "BA", "DT", "TS", "G", "Ver", "Uri", "Xml", "Sbk", "SS",
        ] {
            assert_eq!(
                orig_props.get(key),
                back_props.get(key),
                "mismatch for {key}"
            );
        }
        // List / Dict properties serialize as `<Obj><LST>/<DCT></Obj>`, which
        // decode as `<Obj>` nodes with `_value` (matching `decode.rs`).
        let list_node = parsed
            .get(parsed.roots()[0].as_ref().unwrap())
            .unwrap()
            .get("List")
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(
            parsed.get(list_node).unwrap().as_list(),
            Some(&[GraphValue::I32(1), GraphValue::String("two".into())][..])
        );
        let dict_node = parsed
            .get(parsed.roots()[0].as_ref().unwrap())
            .unwrap()
            .get("Dict")
            .unwrap()
            .as_ref()
            .unwrap();
        assert_eq!(
            parsed.get(dict_node).unwrap().as_dict(),
            Some(&[(GraphValue::String("k".into()), GraphValue::Bool(false))][..])
        );
    }

    #[test]
    fn dangling_ref_bom_objs_wrapper_and_nesting_limit() {
        let xml = "\u{FEFF}<Objs><Obj RefId=\"0\"/><Ref RefId=\"999\"/><Ref/><S/></Objs>";
        let g = parse_clixml_graph(xml).unwrap();
        assert_eq!(g.roots().len(), 4);
        assert!(g.roots()[0].as_ref().is_some());
        assert!(g.roots()[1].is_null());
        assert!(g.roots()[2].is_null());
        assert_eq!(g.roots()[3].as_str(), Some(""));

        // Exceeding MAX_NESTING_DEPTH must return a clean Clixml error.
        let mut deep = String::new();
        for i in 0..=MAX_NESTING_DEPTH {
            let _ = write!(deep, r#"<Obj RefId="{i}"><MS>"#);
        }
        deep.push_str("<S N=\"X\">hi</S>");
        for _ in 0..=MAX_NESTING_DEPTH {
            deep.push_str("</MS></Obj>");
        }
        let err = parse_clixml_graph(&deep).unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
    }

    #[test]
    fn shared_object_across_dict_keys_and_values_and_multiple_roots() {
        // Mirrors PowerShell's real `$o = [pscustomobject]@{Name='x'}; @($o, @{k=$o})`
        let xml = concat!(
            r#"<Objs Version="1.1.0.1">"#,
            r#"<Obj RefId="0"><MS><S N="Name">shared</S></MS></Obj>"#,
            r#"<Obj RefId="1"><DCT><En><S N="Key">a</S><Ref N="Value" RefId="0"/></En><En><Ref N="Key" RefId="0"/><I32 N="Value">5</I32></En></DCT></Obj>"#,
            r#"</Objs>"#,
        );
        let g = parse_clixml_graph(xml).unwrap();
        assert_eq!(g.roots().len(), 2);
        let shared = g.roots()[0].as_ref().unwrap();
        assert_eq!(g.ref_count(shared), 3);

        let encoded = to_clixml_graph(&g);
        assert!(
            encoded.contains(r#"<Ref N="Value" RefId="0"/>"#),
            "{encoded}"
        );
        assert!(encoded.contains(r#"<Ref N="Key" RefId="0"/>"#), "{encoded}");
        assert_eq!(parse_clixml_graph(&encoded).unwrap(), g);
    }

    #[test]
    fn graph_accessors_and_conversions() {
        let mut g = ClixmlGraph::new();
        assert!(g.is_empty());
        let id = g.add_object(GraphObject::new().with("Flag", true).with("Count", 7i32));
        g.add_root(id);
        assert!(!g.is_empty());
        assert_eq!(id.index(), 0);

        assert_eq!(GraphValue::from(true).as_bool(), Some(true));
        assert_eq!(GraphValue::from(10i32).as_i32(), Some(10));
        assert_eq!(GraphValue::from(10i64).as_i64(), Some(10));
        assert_eq!(GraphValue::from(10u32).as_i32(), Some(10));
        assert_eq!(GraphValue::from(10u64).as_i64(), Some(10));
        assert_eq!(GraphValue::from("hi").as_str(), Some("hi"));
        assert_eq!(GraphValue::from(String::from("s")).as_str(), Some("s"));
        assert_eq!(GraphValue::from(1.5f64), GraphValue::Double(1.5));
        assert_eq!(GraphValue::from(Uuid::nil()), GraphValue::Guid(Uuid::nil()));
        assert_eq!(
            GraphValue::from(vec![GraphValue::Null]).as_list(),
            Some(&[GraphValue::Null][..])
        );
        // Dangling NodeId encodes cleanly to <Nil/> and materializes to Null.
        let mut dangling = ClixmlGraph::new();
        dangling.add_root(NodeId(99));
        assert_eq!(to_clixml_graph(&dangling), "<Nil/>");
        assert_eq!(dangling.to_ps_values().unwrap(), vec![PsValue::Null]);
    }

    #[test]
    fn empty_elements_non_self_closing_refs_props_and_eof_errors() {
        let xml = concat!(
            r#"<Objs>"#,
            r#"<Obj RefId="0"><TN RefId="0"><T>T1</T></TN><ToString/><Props><Nil N="Empty"/><S N="A">ok</S></Props></Obj>"#,
            r#"<Obj RefId="1"><TNRef RefId="0"></TNRef><LST/></Obj>"#,
            r#"<Obj RefId="2"><DCT/></Obj>"#,
            r#"<Obj RefId="3"><Ref RefId="0"/></Obj>"#,
            r#"<Ref RefId="0">ignored-child</Ref>"#,
            r#"<Obj RefId="4"><DCT><En></En><En><S N="Key">k</S><Nil N="Value"/></En></DCT></Obj>"#,
            r#"<SBK/><BA/><SS/><XD/><URI/><Version/><DT/><TS/><Unknown/>"#,
            r#"</Objs>"#,
        );
        let g = parse_clixml_graph(xml).unwrap();
        assert_eq!(g.roots().len(), 14);
        let id0 = g.roots()[0].as_ref().unwrap();
        let id1 = g.roots()[1].as_ref().unwrap();
        let id2 = g.roots()[2].as_ref().unwrap();
        let id3 = g.roots()[3].as_ref().unwrap();
        let id4 = g.roots()[5].as_ref().unwrap();
        assert_eq!(g.get(id0).unwrap().to_string.as_deref(), Some(""));
        assert!(g.get(id0).unwrap().get("Empty").unwrap().is_null());
        assert_eq!(g.get(id1).unwrap().type_names, vec!["T1"]);
        assert_eq!(g.get(id1).unwrap().as_list(), Some(&[][..]));
        assert_eq!(g.get(id2).unwrap().as_dict(), Some(&[][..]));
        assert_eq!(
            g.get(id3)
                .unwrap()
                .get("_value")
                .and_then(GraphValue::as_ref),
            Some(id0)
        );
        assert_eq!(g.roots()[4].as_ref(), Some(id0));
        assert_eq!(
            g.get(id4).unwrap().as_dict(),
            Some(
                &[
                    (GraphValue::Null, GraphValue::Null),
                    (GraphValue::String("k".into()), GraphValue::Null),
                ][..]
            )
        );

        // Round-trip special floats, non-BMP char, and duplicate Obj RefId overwrite.
        let mut special = ClixmlGraph::new();
        let n = special.add_object(
            GraphObject::new()
                .with("Inf", GraphValue::Double(f64::INFINITY))
                .with("NegInf", GraphValue::Double(f64::NEG_INFINITY))
                .with("Emoji", GraphValue::Char('😀')),
        );
        special.add_root(n);
        let wire = to_clixml_graph(&special);
        let back = parse_clixml_graph(&wire).unwrap();
        let bn = back.get(back.roots()[0].as_ref().unwrap()).unwrap();
        assert_eq!(bn.get("Inf"), Some(&GraphValue::Double(f64::INFINITY)));
        assert_eq!(
            bn.get("NegInf"),
            Some(&GraphValue::Double(f64::NEG_INFINITY))
        );
        assert_eq!(
            bn.get("Emoji"),
            Some(&GraphValue::Char(char::REPLACEMENT_CHARACTER))
        );

        // Duplicate RefId overwrites lookup table without corrupting earlier node.
        let dup = concat!(
            r#"<Obj RefId="0"><MS><S N="V">first</S></MS></Obj>"#,
            r#"<Obj RefId="0"><MS><S N="V">second</S></MS></Obj>"#,
            r#"<Ref RefId="0"/>"#,
        );
        let dg = parse_clixml_graph(dup).unwrap();
        assert_eq!(dg.node_count(), 2);
        assert_eq!(dg.roots()[2].as_ref(), dg.roots()[1].as_ref());
        assert_ne!(dg.roots()[0].as_ref(), dg.roots()[1].as_ref());

        // Truncated XML documents fail cleanly with PsrpError::Clixml.
        for bad in [
            "<Objs>",
            "<Obj RefId=\"0\">",
            "<Obj RefId=\"0\"><MS>",
            "<Obj RefId=\"0\"><LST>",
            "<Obj RefId=\"0\"><DCT>",
            "<Obj RefId=\"0\"><DCT><En>",
        ] {
            let err = parse_clixml_graph(bad).unwrap_err();
            assert!(matches!(err, PsrpError::Clixml(_)), "{bad} => {err:?}");
        }
    }

    #[test]
    fn self_closing_embedded_obj_and_scalar_preserve_refs_and_values() {
        let xml =
            r#"<Obj RefId="0"><Obj RefId="1"/></Obj><Ref RefId="1"/><Obj RefId="2"><S/></Obj>"#;
        let g = parse_clixml_graph(xml).unwrap();
        assert_eq!(g.roots().len(), 3);
        let r0 = g.resolve(&g.roots()[0]).unwrap();
        let id1 = r0.get("_value").and_then(GraphValue::as_ref).unwrap();
        assert_eq!(g.roots()[1].as_ref(), Some(id1));
        assert_eq!(
            g.resolve(&g.roots()[2]).unwrap().get("_value"),
            Some(&GraphValue::String(String::new()))
        );
    }

    #[test]
    fn self_closing_scalar_at_max_nesting_depth_is_rejected_consistently() {
        let mut deep_empty = String::new();
        for i in 0..MAX_NESTING_DEPTH {
            let _ = write!(deep_empty, r#"<Obj RefId="{i}"><MS>"#);
        }
        deep_empty.push_str(r#"<S N="Leaf"/>"#);
        for _ in 0..MAX_NESTING_DEPTH {
            deep_empty.push_str("</MS></Obj>");
        }
        let err = parse_clixml_graph(&deep_empty).unwrap_err();
        assert!(matches!(err, PsrpError::Clixml(_)), "{err:?}");
    }

    #[test]
    fn nested_obj_list_40_levels_materializes_without_double_counting_depth() {
        let mut xml = String::new();
        for i in 0..40u32 {
            let _ = write!(xml, r#"<Obj RefId="{i}"><LST>"#);
        }
        xml.push_str("<I32>9</I32>");
        for _ in 0..40u32 {
            xml.push_str("</LST></Obj>");
        }
        let g = parse_clixml_graph(&xml).unwrap();
        let materialized = g.to_ps_values().unwrap();
        assert_eq!(materialized.len(), 1);
    }

    #[test]
    fn tight_limits_reject_large_tn_text_and_materialization_before_allocation() {
        // Many empty <T></T> entries inside <TN> trip the limit inside the loop.
        let mut tn_xml = String::from(r#"<Obj RefId="0"><TN RefId="0">"#);
        for _ in 0..500 {
            tn_xml.push_str("<T></T>");
        }
        tn_xml.push_str("</TN></Obj>");
        assert!(matches!(
            parse_clixml_graph_with_limit(&tn_xml, 512),
            Err(PsrpError::Clixml(_))
        ));

        // Huge <S> fails fast inside read_text_bounded under a tight limit.
        let big_s = format!("<S>{}</S>", "a".repeat(20_000));
        assert!(matches!(
            parse_clixml_graph_with_limit(&big_s, 256),
            Err(PsrpError::Clixml(_))
        ));

        // Pre-charge guards in `to_ps_values_with_limit` reject large String,
        // List, Dict, and Object before allocating full container capacities.
        let mut g_str = ClixmlGraph::new();
        g_str.add_root(GraphValue::String("x".repeat(4096)));
        assert!(matches!(
            g_str.to_ps_values_with_limit(256),
            Err(PsrpError::Clixml(_))
        ));

        let mut g_list = ClixmlGraph::new();
        g_list.add_root(GraphValue::List(vec![GraphValue::Null; 200]));
        assert!(matches!(
            g_list.to_ps_values_with_limit(512),
            Err(PsrpError::Clixml(_))
        ));

        let mut g_dict = ClixmlGraph::new();
        g_dict.add_root(GraphValue::Dict(vec![
            (GraphValue::Null, GraphValue::Null);
            200
        ]));
        assert!(matches!(
            g_dict.to_ps_values_with_limit(512),
            Err(PsrpError::Clixml(_))
        ));
    }

    #[test]
    fn obj_with_both_list_and_ms_note_properties_and_orphan_arena_cycle() {
        let xml = concat!(
            r#"<Obj RefId="0">"#,
            r#"<LST><Obj RefId="1"><MS><S N="Tag">item</S></MS></Obj></LST>"#,
            r#"<MS><Ref N="First" RefId="1"/><S N="Note">extra</S></MS>"#,
            r#"</Obj>"#,
        );
        let g = parse_clixml_graph(xml).unwrap();
        let root_obj = g.resolve(&g.roots()[0]).unwrap();
        let item_id = root_obj.as_list().unwrap()[0].as_ref().unwrap();
        assert_eq!(
            root_obj.get("First").and_then(GraphValue::as_ref),
            Some(item_id)
        );
        assert_eq!(
            root_obj.get("Note").and_then(GraphValue::as_str),
            Some("extra")
        );
        let wire = to_clixml_graph(&g);
        assert!(wire.contains(r#"<Ref N="First" RefId="1"/>"#), "{wire}");
        assert_eq!(parse_clixml_graph(&wire).unwrap(), g);

        // Unreachable standalone cycle: `has_cycles()` reports it, while
        // `to_ps_values()` and `to_clixml_graph()` only traverse roots.
        let mut with_orphan = ClixmlGraph::new();
        let ok_root = with_orphan.add_object(GraphObject::new().with("Ok", true));
        let orphan = with_orphan.add_object(GraphObject::new());
        with_orphan.get_mut(orphan).unwrap().insert("Loop", orphan);
        with_orphan.add_root(ok_root);
        assert!(with_orphan.has_cycles());
        assert!(!with_orphan.has_shared_refs());
        assert_eq!(with_orphan.to_ps_values().unwrap().len(), 1);
        assert!(
            !parse_clixml_graph(&with_orphan.to_clixml())
                .unwrap()
                .has_cycles()
        );
    }

    #[test]
    fn display_redacts_secure_string_and_iterative_drop_handles_deep_lists() {
        let secret = GraphValue::SecureString("top-secret".into());
        assert_eq!(format!("{secret}"), "<SecureString>");
        assert_eq!(format!("{}", GraphValue::Ref(NodeId(3))), "<Ref#3>");
        assert_eq!(
            format!(
                "{}",
                GraphValue::Dict(vec![(GraphValue::from("pw"), secret)])
            ),
            "{pw: <SecureString>}"
        );

        // Numeric & byte accessors / From parity with PsValue.
        assert_eq!(GraphValue::from(5u8).as_u32(), Some(5));
        assert_eq!(GraphValue::from(5u16).as_u64(), Some(5));
        assert_eq!(GraphValue::from(-5i8).as_u32(), None);
        assert_eq!(GraphValue::from(-5i16).as_u64(), None);
        assert_eq!(GraphValue::from(1.25f32).as_f64(), Some(1.25));
        assert_eq!(GraphValue::from('a'), GraphValue::Char('a'));
        assert_eq!(
            GraphValue::from(vec![1u8, 2]),
            GraphValue::Bytes(vec![1, 2])
        );
        assert_eq!(
            GraphValue::from(&[3u8, 4][..]),
            GraphValue::Bytes(vec![3, 4])
        );

        // Dropping a 2,000-level nested List uses iterative `Drop` (no stack overflow).
        let mut deep = GraphValue::Null;
        for _ in 0..2_000 {
            deep = GraphValue::List(vec![deep]);
        }
        drop(deep);
    }
}
