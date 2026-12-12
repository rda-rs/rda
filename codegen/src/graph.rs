//! The reference graph between component schemas, and the layer report built on it.
//!
//! The report answers the questions that decide how generated code is organised:
//! are there reference cycles, how deep do the references go, and which schemas
//! are shared between request bodies and responses. It is printed by
//! `rda-codegen report` and pinned by tests, so a schema update that changes the
//! structure is noticed in review.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use crate::openapi::{Schema, Spec};

/// Component names referenced from `schema`, directly or through nested shapes.
pub fn references(schema: &Schema, out: &mut BTreeSet<String>) {
    match schema {
        Schema::Ref(name) => {
            out.insert(name.clone());
        }
        Schema::Object {
            properties,
            additional,
            ..
        } => {
            for (_, property) in properties {
                references(property, out);
            }
            if let Some(extra) = additional {
                references(extra, out);
            }
        }
        Schema::Array(items) | Schema::Fixed { inner: items, .. } => references(items, out),
        Schema::OneOf(items) | Schema::AnyOf(items) | Schema::AllOf(items) => {
            for item in items {
                references(item, out);
            }
        }
        Schema::Enum { .. } | Schema::Primitive { .. } | Schema::Any | Schema::Invalid(_) => {}
    }
}

/// The reference graph: for every component schema, the components it refers to.
#[derive(Debug)]
pub struct Graph {
    /// Outgoing references per component.
    pub edges: BTreeMap<String, BTreeSet<String>>,
}

impl Graph {
    /// Builds the graph of the component schemas of `spec`.
    ///
    /// # Errors
    ///
    /// Returns the list of dangling references (to components that do not exist).
    pub fn build(spec: &Spec) -> Result<Self, String> {
        let mut edges = BTreeMap::new();
        let mut dangling = BTreeSet::new();
        for (name, schema) in &spec.schemas {
            let mut refs = BTreeSet::new();
            references(schema, &mut refs);
            dangling.extend(
                refs.iter()
                    .filter(|r| !spec.schemas.contains_key(*r))
                    .cloned(),
            );
            edges.insert(name.clone(), refs);
        }
        if dangling.is_empty() {
            Ok(Self { edges })
        } else {
            Err(format!("dangling schema references: {dangling:?}"))
        }
    }

    /// Every component reachable from `roots`, the roots included.
    pub fn closure<'a>(&self, roots: impl IntoIterator<Item = &'a String>) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut stack: Vec<String> = roots.into_iter().cloned().collect();
        while let Some(node) = stack.pop() {
            if seen.insert(node.clone()) {
                stack.extend(self.edges.get(&node).into_iter().flatten().cloned());
            }
        }
        seen
    }

    /// The reference cycles: strongly connected components with more than one
    /// member, and components that refer to themselves (Tarjan's algorithm).
    pub fn cycles(&self) -> Vec<Vec<String>> {
        struct State<'g> {
            graph: &'g Graph,
            index: BTreeMap<&'g str, usize>,
            low: BTreeMap<&'g str, usize>,
            stack: Vec<&'g str>,
            on_stack: BTreeSet<&'g str>,
            out: Vec<Vec<String>>,
        }
        fn visit<'g>(s: &mut State<'g>, node: &'g str) {
            let i = s.index.len();
            s.index.insert(node, i);
            s.low.insert(node, i);
            s.stack.push(node);
            s.on_stack.insert(node);
            for next in s.graph.edges.get(node).into_iter().flatten() {
                let next = next.as_str();
                if !s.index.contains_key(next) {
                    visit(s, next);
                    let low = s.low[node].min(s.low[next]);
                    s.low.insert(node, low);
                } else if s.on_stack.contains(next) {
                    let low = s.low[node].min(s.index[next]);
                    s.low.insert(node, low);
                }
            }
            if s.low[node] == s.index[node] {
                let mut component = Vec::new();
                while let Some(member) = s.stack.pop() {
                    s.on_stack.remove(member);
                    component.push(member.to_owned());
                    if member == node {
                        break;
                    }
                }
                let self_loop = s.graph.edges.get(node).is_some_and(|e| e.contains(node));
                if component.len() > 1 || self_loop {
                    component.sort();
                    s.out.push(component);
                }
            }
        }
        let mut state = State {
            graph: self,
            index: BTreeMap::new(),
            low: BTreeMap::new(),
            stack: Vec::new(),
            on_stack: BTreeSet::new(),
            out: Vec::new(),
        };
        for node in self.edges.keys() {
            if !state.index.contains_key(node.as_str()) {
                visit(&mut state, node);
            }
        }
        state.out.sort();
        state.out
    }
}

/// Structural facts about the schema, printed by `rda-codegen report`.
#[derive(Debug)]
pub struct Report {
    /// Number of path templates.
    pub paths: usize,
    /// Number of operations.
    pub operations: usize,
    /// Number of component schemas.
    pub schemas: usize,
    /// Component schemas that are enums.
    pub enums: BTreeSet<String>,
    /// Component schemas that are plain primitives (ID and integer types).
    pub primitives: BTreeSet<String>,
    /// Reference cycles.
    pub cycles: Vec<Vec<String>>,
    /// Components reachable from request parameters and bodies.
    pub request_closure: BTreeSet<String>,
    /// Components reachable from response bodies.
    pub response_closure: BTreeSet<String>,
    /// Problems tolerated by the reader.
    pub warnings: Vec<String>,
}

impl Report {
    /// Builds the report for `spec`.
    ///
    /// # Errors
    ///
    /// Fails when the schema has dangling references.
    pub fn build(spec: &Spec) -> Result<Self, String> {
        let graph = Graph::build(spec)?;
        let roots = |pick: fn(&crate::openapi::Operation) -> Vec<&Schema>| {
            let mut refs = BTreeSet::new();
            for op in &spec.operations {
                for schema in pick(op) {
                    references(schema, &mut refs);
                }
            }
            graph.closure(&refs)
        };
        let kind = |f: fn(&Schema) -> bool| -> BTreeSet<String> {
            spec.schemas
                .iter()
                .filter(|(_, s)| f(s))
                .map(|(n, _)| n.clone())
                .collect()
        };
        Ok(Self {
            paths: spec.path_count,
            operations: spec.operations.len(),
            schemas: spec.schemas.len(),
            enums: kind(|s| matches!(s, Schema::Enum { .. })),
            primitives: kind(|s| matches!(s, Schema::Primitive { .. })),
            cycles: graph.cycles(),
            request_closure: roots(|op| op.parameters.iter().chain(&op.request).collect()),
            response_closure: roots(|op| op.responses.iter().collect()),
            warnings: spec.warnings.clone(),
        })
    }

    /// Components used by both request bodies and responses.
    pub fn shared(&self) -> BTreeSet<String> {
        self.request_closure
            .intersection(&self.response_closure)
            .cloned()
            .collect()
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shared = self.shared();
        let shared_other: Vec<_> = shared
            .iter()
            .filter(|n| !self.enums.contains(*n))
            .map(String::as_str)
            .collect();
        writeln!(f, "paths:      {}", self.paths)?;
        writeln!(f, "operations: {}", self.operations)?;
        writeln!(
            f,
            "schemas:    {} ({} enums, {} primitives)",
            self.schemas,
            self.enums.len(),
            self.primitives.len()
        )?;
        writeln!(f, "cycles:     {:?}", self.cycles)?;
        writeln!(
            f,
            "request closure:  {} schemas",
            self.request_closure.len()
        )?;
        writeln!(
            f,
            "response closure: {} schemas",
            self.response_closure.len()
        )?;
        writeln!(
            f,
            "shared:     {} ({} enums + {:?})",
            shared.len(),
            shared.len() - shared_other.len(),
            shared_other
        )?;
        writeln!(f, "warnings:   {}", self.warnings.len())?;
        for warning in &self.warnings {
            writeln!(f, "  - {warning}")?;
        }
        Ok(())
    }
}
