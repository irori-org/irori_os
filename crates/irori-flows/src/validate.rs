//! Layer 3 (`docs/specs/flows.md` §4): the graph, and the flow against the home.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use irori_flow_types::api::{Problem, Severity};
use irori_flow_types::{
    Condition, Flow, Given, InputKind, MAX_CALL_DEPTH, Node, NodeId, Port, ROUND, Repeat, Trigger,
    WaitUntil, Wire,
};
use irori_rules::{ExprString, RegistryView, VarKind};
use irori_types::RuleId;

use crate::engine::MAX_STEPS;

/// The other flows, as a flow's `run` steps see them (`docs/specs/flows.md` §4).
pub trait Flows {
    /// The flow `id`, if the flow being checked may run it. `None` both for a flow that isn't
    /// there and for one it may not run (another person's), so the two read the same.
    fn flow(&self, id: &RuleId) -> Option<&Flow>;
    /// Why `id` can't run, if it can't: its first error, as its owner has the home.
    fn broken(&self, id: &RuleId) -> Option<String>;
}

/// No other flows: every `run` step names a flow that isn't there.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoFlows;

impl Flows for NoFlows {
    fn flow(&self, _: &RuleId) -> Option<&Flow> {
        None
    }
    fn broken(&self, _: &RuleId) -> Option<String> {
        None
    }
}

/// These flows, all of them callable by the flow being checked and none of them broken: for
/// tests and simulations.
impl Flows for BTreeMap<RuleId, Flow> {
    fn flow(&self, id: &RuleId) -> Option<&Flow> {
        self.get(id)
    }
    fn broken(&self, _: &RuleId) -> Option<String> {
        None
    }
}

/// Everything wrong with `flow`, errors first. Errors unarm it; warnings don't.
///
/// This is the home's own flow: it may send anything and watch anything the home has. A
/// regular user's is [`check_for`].
pub fn check(flow: &Flow, registry: &impl RegistryView) -> Vec<Problem> {
    check_for(flow, registry, true)
}

/// As [`check`], for a flow whose owner may run the home or not (`docs/specs/access.md` §4).
///
/// What the owner can see is the `registry` handed in: the caller narrows it to their rooms, so
/// an entity outside them is "unknown" here like one that was never there. What is left is the
/// role: a regular user's flow may not send a command only an owner may send, nor wait for an
/// event that is not an entity's.
pub fn check_for(flow: &Flow, registry: &impl RegistryView, runs_the_home: bool) -> Vec<Problem> {
    check_with(flow, registry, runs_the_home, &NoFlows)
}

/// As [`check_for`], with the flows its `run` steps may call.
pub fn check_with(
    flow: &Flow,
    registry: &impl RegistryView,
    runs_the_home: bool,
    flows: &impl Flows,
) -> Vec<Problem> {
    let mut problems = Vec::new();
    check_called(flow, &mut problems);
    let wires_ok = check_wires(flow, &mut problems);
    if !flow.nodes.values().any(Node::is_trigger) {
        problems.push(error(
            None,
            None,
            "a flow needs a trigger: nothing would ever start it",
        ));
    }
    // The rest walks the graph, which only makes sense once every wire joins real ports.
    if wires_ok {
        let (order, _) = forward_order(flow);
        check_reachable(flow, &mut problems);
        check_joins(flow, &mut problems);
        check_circles(flow, &mut problems);
        check_merges(flow, &mut problems);
        let vars = check_vars(flow, &order, registry, &mut problems);
        check_home(flow, registry, &vars, runs_the_home, &mut problems);
        check_runs(flow, registry, &vars, flows, &mut problems);
    }
    problems.sort_by_key(|problem| std::cmp::Reverse(problem.severity));
    problems
}

fn error(node: Option<&NodeId>, wire: Option<usize>, message: impl Into<String>) -> Problem {
    Problem {
        severity: Severity::Error,
        node: node.cloned(),
        wire,
        field: None,
        message: message.into(),
    }
}

fn warning(node: Option<&NodeId>, wire: Option<usize>, message: impl Into<String>) -> Problem {
    Problem {
        severity: Severity::Warning,
        ..error(node, wire, message)
    }
}

/// A callable flow has one `called` trigger, and only a callable flow has one.
fn check_called(flow: &Flow, problems: &mut Vec<Problem>) {
    let called: Vec<&NodeId> = flow
        .nodes
        .iter()
        .filter(|(_, node)| {
            matches!(
                node,
                Node::Trigger {
                    trigger: Trigger::Called {}
                }
            )
        })
        .map(|(id, _)| id)
        .collect();
    match (&flow.callable, called.as_slice()) {
        (None, ids) => {
            for id in ids {
                problems.push(error(
                    Some(id),
                    None,
                    "only a callable flow can be run by another flow; make this flow callable or \
                     remove this trigger",
                ));
            }
        }
        (Some(_), []) => problems.push(error(
            None,
            None,
            "a callable flow needs a `called` trigger: where a run from another flow starts",
        )),
        (Some(_), [_, more @ ..]) => {
            for id in more {
                problems.push(error(
                    Some(id),
                    None,
                    "a callable flow has one `called` trigger, and this is a second",
                ));
            }
        }
    }
}

/// What a run started at the `called` trigger has set before its first step: the inputs, and
/// `round`. Empty for a flow that isn't callable.
fn called_vars(flow: &Flow) -> BTreeMap<String, VarKind> {
    let Some(callable) = &flow.callable else {
        return BTreeMap::new();
    };
    callable
        .inputs
        .iter()
        .map(|(name, input)| (name.as_str().to_owned(), var_kind(input.kind())))
        .chain([(ROUND.to_owned(), VarKind::Number)])
        .collect()
}

fn var_kind(kind: InputKind) -> VarKind {
    match kind {
        InputKind::Text => VarKind::String,
        InputKind::Number => VarKind::Number,
        InputKind::Bool => VarKind::Bool,
    }
}

/// Each `run` step against the flow it runs: that flow is there and callable, gets every input
/// it needs and each of the right kind, can run, and doesn't lead back here or too deep.
fn check_runs(
    flow: &Flow,
    registry: &impl RegistryView,
    vars: &BTreeMap<String, VarKind>,
    flows: &impl Flows,
    problems: &mut Vec<Problem>,
) {
    // This flow as it's being checked, not as it was saved: a draft may change what it calls.
    let get = |id: &RuleId| {
        if *id == flow.id {
            Some(flow)
        } else {
            flows.flow(id)
        }
    };
    // How deep each flow's calls go, worked out once for all of this flow's steps.
    let mut depths = BTreeMap::new();
    for (id, node) in &flow.nodes {
        let Node::Run {
            flow: target,
            inputs,
            ..
        } = node
        else {
            continue;
        };
        let at = |field: Option<String>, message: String| Problem {
            severity: Severity::Error,
            node: Some(id.clone()),
            wire: None,
            field,
            message,
        };
        let Some(callee) = get(target) else {
            problems.push(at(
                Some("flow".into()),
                format!("there is no flow `{target}` to run"),
            ));
            continue;
        };
        let Some(callable) = &callee.callable else {
            problems.push(at(
                Some("flow".into()),
                format!("`{target}` can't be run from another flow: it isn't callable"),
            ));
            continue;
        };
        for (name, given) in inputs {
            let field = Some(format!("inputs/{name}"));
            let Some(input) = callable.inputs.get(name) else {
                problems.push(at(field, format!("`{target}` has no input called {name}")));
                continue;
            };
            let kind = input.kind();
            match given {
                Given::Fixed(value) if !kind.fits(value) => problems.push(at(
                    field,
                    format!("{name} has to be {}, not {value}", kind.words()),
                )),
                Given::Fixed(_) => {}
                Given::Worked(worked) => match irori_rules::inspect(&worked.expr, registry, vars) {
                    Ok(inspected)
                        if inspected.kind == VarKind::Scalar
                            || inspected.kind == var_kind(kind) => {}
                    Ok(inspected) => problems.push(at(
                        field,
                        format!(
                            "{name} has to be {}, but this gives {}",
                            kind.words(),
                            kind_word(inspected.kind)
                        ),
                    )),
                    // Variables are checked with the paths; don't say it twice.
                    Err(reason) if reason.starts_with("var(") => {}
                    Err(reason) => problems.push(at(field, reason)),
                },
            }
        }
        for (name, input) in &callable.inputs {
            if input.default().is_none() && !inputs.contains_key(name) {
                problems.push(at(
                    Some(format!("inputs/{name}")),
                    format!(
                        "`{target}` needs {name} ({}), and it has no default",
                        input.kind().words()
                    ),
                ));
            }
        }
        // Where its calls lead: back here, round some other circle, or too deep.
        let mut path = vec![flow.id.clone()];
        match below(target, &get, &mut path, &mut depths) {
            Err(ring) => {
                let ring: Vec<String> = ring.iter().map(ToString::to_string).collect();
                problems.push(at(
                    Some("flow".into()),
                    format!("these flows run each other in a ring: {}", ring.join(" → ")),
                ));
                continue;
            }
            Ok(depth) if depth > MAX_CALL_DEPTH => problems.push(at(
                Some("flow".into()),
                format!(
                    "this runs flows {depth} deep; at most {MAX_CALL_DEPTH} flows can run one \
                     inside another"
                ),
            )),
            Ok(_) => {}
        }
        if *target != flow.id
            && let Some(why) = flows.broken(target)
        {
            problems.push(at(
                Some("flow".into()),
                format!("`{target}` can't run: {why}"),
            ));
        }
        if !callee.enabled {
            problems.push(Problem {
                severity: Severity::Warning,
                ..at(
                    Some("flow".into()),
                    format!("`{target}` is turned off, so this step fails until it is turned on"),
                )
            });
        }
    }
}

/// How many flows deep the calls go from `id`, itself counted, or the ring they go round. `path`
/// is the flows that led here; `depths` what each flow already looked at came to, so a flow run
/// from many steps or many flows is looked at once. A depth past any flow may go counts as one
/// more than the most, which is all a check needs to know.
fn below<'a>(
    id: &RuleId,
    get: &impl Fn(&RuleId) -> Option<&'a Flow>,
    path: &mut Vec<RuleId>,
    depths: &mut BTreeMap<RuleId, usize>,
) -> Result<usize, Vec<RuleId>> {
    if let Some(at) = path.iter().position(|seen| seen == id) {
        let mut ring = path[at..].to_vec();
        ring.push(id.clone());
        return Err(ring);
    }
    if let Some(depth) = depths.get(id) {
        return Ok(*depth);
    }
    let Some(flow) = get(id) else {
        return Ok(1);
    };
    let next: BTreeSet<&RuleId> = flow.runs().map(|(_, next)| next).collect();
    path.push(id.clone());
    let mut deepest = 0;
    for next in next {
        deepest = deepest.max(below(next, get, path, depths)?);
    }
    path.pop();
    let depth = (deepest + 1).min(MAX_CALL_DEPTH + 2);
    depths.insert(id.clone(), depth);
    Ok(depth)
}

/// Every flow `flow`'s `run` steps may reach, near or far, `flow` itself left out: what a dry
/// run or a backtest of it needs beside it.
pub fn called_flows(flow: &Flow, flows: &impl Flows) -> Vec<Flow> {
    let mut seen = BTreeSet::from([flow.id.clone()]);
    let mut found = Vec::new();
    let mut queue: VecDeque<RuleId> = flow.runs().map(|(_, id)| id.clone()).collect();
    while let Some(id) = queue.pop_front() {
        if !seen.insert(id.clone()) {
            continue;
        }
        if let Some(callee) = flows.flow(&id) {
            queue.extend(callee.runs().map(|(_, id)| id.clone()));
            found.push(callee.clone());
        }
    }
    found
}

/// Every wire joins real nodes by real ports, once. `false` if any doesn't.
fn check_wires(flow: &Flow, problems: &mut Vec<Problem>) -> bool {
    let before = problems.len();
    let mut seen = BTreeSet::new();
    for (i, wire) in flow.wires.iter().enumerate() {
        let Some(from) = flow.nodes.get(&wire.from.node) else {
            problems.push(error(
                None,
                Some(i),
                format!("a wire starts at `{}`, which is not a node", wire.from.node),
            ));
            continue;
        };
        if !from.ports().contains(&wire.from.port) {
            let ports: Vec<String> = from.ports().iter().map(ToString::to_string).collect();
            problems.push(error(
                Some(&wire.from.node),
                Some(i),
                if ports.is_empty() {
                    format!(
                        "a {} has no way out, so nothing can be wired from it",
                        from.kind()
                    )
                } else {
                    format!(
                        "a {} has no `{}` port; it has {}",
                        from.kind(),
                        wire.from.port,
                        ports.join(", ")
                    )
                },
            ));
        }
        match flow.nodes.get(&wire.to) {
            None => problems.push(error(
                None,
                Some(i),
                format!("a wire goes to `{}`, which is not a node", wire.to),
            )),
            Some(to) if to.is_trigger() => problems.push(error(
                Some(&wire.to),
                Some(i),
                "nothing can be wired into a trigger: it only starts runs",
            )),
            Some(_) => {}
        }
        if !seen.insert(wire) {
            problems.push(error(
                Some(&wire.from.node),
                Some(i),
                format!("the wire {wire} is there twice"),
            ));
        }
    }
    problems.len() == before
}

/// The nodes in an order where every wire goes forward, but for the wires that go back round a
/// circle (F1), which are answered by their index in `flow.wires`. Which wire of a circle is the
/// one going back is decided by walking from the triggers, so it is the one that closes it.
pub fn forward_order(flow: &Flow) -> (Vec<NodeId>, BTreeSet<usize>) {
    fn walk<'a>(
        flow: &'a Flow,
        id: &'a NodeId,
        on_path: &mut BTreeSet<&'a NodeId>,
        done: &mut BTreeSet<&'a NodeId>,
        back: &mut BTreeSet<usize>,
    ) {
        on_path.insert(id);
        for (i, wire) in flow.wires.iter().enumerate() {
            if &wire.from.node != id {
                continue;
            }
            if on_path.contains(&wire.to) {
                back.insert(i);
            } else if !done.contains(&wire.to) && flow.nodes.contains_key(&wire.to) {
                walk(flow, &wire.to, on_path, done, back);
            }
        }
        on_path.remove(id);
        done.insert(id);
    }
    let mut back = BTreeSet::new();
    let mut done = BTreeSet::new();
    let starts = flow
        .nodes
        .iter()
        .filter(|(_, node)| node.is_trigger())
        .chain(flow.nodes.iter().filter(|(_, node)| !node.is_trigger()))
        .map(|(id, _)| id);
    for id in starts {
        if !done.contains(id) {
            walk(flow, id, &mut BTreeSet::new(), &mut done, &mut back);
        }
    }

    // With the wires going back left out, what's left runs one way.
    let forward = |i: &usize| !back.contains(i);
    let mut incoming: BTreeMap<&NodeId, usize> = flow.nodes.keys().map(|id| (id, 0)).collect();
    for (_, wire) in flow.wires.iter().enumerate().filter(|(i, _)| forward(i)) {
        if let Some(count) = incoming.get_mut(&wire.to) {
            *count += 1;
        }
    }
    let mut ready: VecDeque<&NodeId> = incoming
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect();
    let mut order = Vec::new();
    while let Some(id) = ready.pop_front() {
        order.push(id.clone());
        for (_, wire) in flow
            .wires
            .iter()
            .enumerate()
            .filter(|(i, wire)| forward(i) && &wire.from.node == id)
        {
            if let Some(count) = incoming.get_mut(&wire.to) {
                *count -= 1;
                if *count == 0 {
                    ready.push_back(&wire.to);
                }
            }
        }
    }
    (order, back)
}

/// Steps that go round in a circle (F1): a circle with no way out other than a failure is
/// warned about, since only the step limit would end it; one can't hold a join, which lets a
/// run's paths through only once.
fn check_circles(flow: &Flow, problems: &mut Vec<Problem>) {
    let reaches: BTreeMap<&NodeId, BTreeSet<NodeId>> =
        flow.nodes.keys().map(|id| (id, reach(flow, id))).collect();
    let reached = |from: &NodeId, to: &NodeId| reaches.get(from).is_some_and(|r| r.contains(to));
    let mut seen: BTreeSet<NodeId> = BTreeSet::new();
    for id in flow.nodes.keys() {
        if seen.contains(id) {
            continue;
        }
        let in_circle = flow
            .wires
            .iter()
            .any(|wire| &wire.from.node == id && reached(&wire.to, id));
        if !in_circle {
            continue;
        }
        let circle: BTreeSet<NodeId> = flow
            .nodes
            .keys()
            .filter(|other| reached(id, other) && reached(other, id))
            .cloned()
            .collect();
        seen.extend(circle.iter().cloned());
        for member in &circle {
            if let Some(Node::Join { .. }) = flow.nodes.get(member) {
                problems.push(error(
                    Some(member),
                    None,
                    "a join can't be part of a circle of steps: it lets a run's paths through \
                     once, so the second time round would end here",
                ));
            }
        }
        // A way out: a port, other than `error`, that leads out of the circle or nowhere (the
        // path ends there), or a `stop`.
        let way_out = circle.iter().any(|member| {
            let Some(node) = flow.nodes.get(member) else {
                return false;
            };
            matches!(node, Node::Stop { .. })
                || node.ports().into_iter().any(|port| {
                    port != Port::Error
                        && flow
                            .wires_from(member, &port)
                            .all(|wire| !circle.contains(&wire.to))
                })
        });
        if !way_out {
            let names: Vec<&str> = circle.iter().map(NodeId::as_str).collect();
            problems.push(warning(
                circle.first(),
                None,
                format!(
                    "these steps go round in a circle with no way out ({}); add one, such as a \
                     condition whose other answer leaves the circle, or the run ends in an error \
                     after {MAX_STEPS} steps",
                    names.join(", ")
                ),
            ));
        }
    }
}

/// Every node reachable from `start`, `start` included.
fn reach(flow: &Flow, start: &NodeId) -> BTreeSet<NodeId> {
    let mut seen = BTreeSet::from([start.clone()]);
    let mut queue = VecDeque::from([start.clone()]);
    while let Some(id) = queue.pop_front() {
        for wire in flow.wires.iter().filter(|wire| wire.from.node == id) {
            if seen.insert(wire.to.clone()) {
                queue.push_back(wire.to.clone());
            }
        }
    }
    seen
}

fn check_reachable(flow: &Flow, problems: &mut Vec<Problem>) {
    let mut reached = BTreeSet::new();
    for (id, node) in &flow.nodes {
        if node.is_trigger() {
            reached.extend(reach(flow, id));
        }
    }
    for id in flow.nodes.keys() {
        if !reached.contains(id) {
            problems.push(warning(
                Some(id),
                None,
                "no trigger leads here, so this never runs",
            ));
        }
    }
}

fn check_joins(flow: &Flow, problems: &mut Vec<Problem>) {
    for (id, node) in &flow.nodes {
        if matches!(node, Node::Join { .. }) && flow.wires_into(id).count() < 2 {
            problems.push(warning(
                Some(id),
                None,
                "a join brings paths together, but fewer than two come in here",
            ));
        }
    }
}

/// F4: two paths of one run that forked meet again at a node other than a join. Paths that part
/// at different ports of one node never both run, and paths from different triggers are
/// different runs; neither counts.
fn check_merges(flow: &Flow, problems: &mut Vec<Problem>) {
    let reaches: BTreeMap<&NodeId, BTreeSet<NodeId>> =
        flow.nodes.keys().map(|id| (id, reach(flow, id))).collect();
    // Whether a token on `lead` can go on to travel `wire`.
    let leads_to = |lead: &Wire, wire: &Wire| {
        lead == wire
            || reaches
                .get(&lead.to)
                .is_some_and(|reached| reached.contains(&wire.from.node))
    };
    // Every port with more than one wire: a fork.
    let mut forks: BTreeMap<(&NodeId, Port), Vec<&Wire>> = BTreeMap::new();
    for wire in &flow.wires {
        forks
            .entry((&wire.from.node, wire.from.port))
            .or_default()
            .push(wire);
    }
    forks.retain(|_, wires| wires.len() > 1);

    for (id, node) in &flow.nodes {
        if matches!(node, Node::Join { .. }) {
            continue;
        }
        let incoming: Vec<&Wire> = flow.wires_into(id).collect();
        let merged = incoming.iter().enumerate().any(|(i, a)| {
            incoming[i + 1..].iter().any(|b| {
                forks.values().any(|fork| {
                    fork.iter().enumerate().any(|(x, left)| {
                        fork.iter()
                            .enumerate()
                            .any(|(y, right)| x != y && leads_to(left, a) && leads_to(right, b))
                    })
                })
            })
        });
        if merged {
            problems.push(warning(
                Some(id),
                None,
                "paths that split earlier meet again here, so this can run more than once per \
                 run; put a join in front of it to run it once",
            ));
        }
    }
}

/// The expressions a node holds, for variables and the home check.
fn node_exprs(node: &Node) -> Vec<&ExprString> {
    fn walk<'a>(condition: &'a Condition, out: &mut Vec<&'a ExprString>) {
        match condition {
            Condition::Expr { expr } => out.push(expr),
            Condition::All { conditions } | Condition::Any { conditions } => {
                for child in conditions {
                    walk(child, out);
                }
            }
            Condition::Not { condition } => walk(condition, out),
            _ => {}
        }
    }
    let mut out = Vec::new();
    match node {
        Node::Gate { condition } => walk(condition, &mut out),
        Node::Switch { cases } => {
            for case in cases {
                walk(case, &mut out);
            }
        }
        Node::Set { expr, .. } => out.push(expr),
        Node::Wait {
            until: WaitUntil::Expr { expr, .. },
            ..
        } => out.push(expr),
        Node::Call {
            data: Some(data), ..
        } => out.extend(data.exprs().into_iter().map(|(_, expr)| expr)),
        Node::Run { inputs, repeat, .. } => {
            out.extend(inputs.values().filter_map(|given| match given {
                Given::Worked(worked) => Some(&worked.expr),
                Given::Fixed(_) => None,
            }));
            if let Some(Repeat::Until { until, .. }) = repeat {
                walk(until, &mut out);
            }
        }
        _ => {}
    }
    out
}

/// Types every variable from its `set`s, and checks each `var()` is set on every path that
/// reaches it. Answers the types, for the home check.
fn check_vars(
    flow: &Flow,
    order: &[NodeId],
    registry: &impl RegistryView,
    problems: &mut Vec<Problem>,
) -> BTreeMap<String, VarKind> {
    // Types, in an order where each set's own expression can use the variables set before it.
    // A called run starts with its inputs and `round` already set.
    let called = called_vars(flow);
    let mut kinds: BTreeMap<String, VarKind> = called.clone();
    if repeats(flow) {
        kinds.insert(ROUND.to_owned(), VarKind::Number);
    }
    for id in order {
        if let Some(Node::Set { name, .. }) = flow.nodes.get(id)
            && name.as_str() == ROUND
            && (flow.callable.is_some() || repeats(flow))
        {
            problems.push(error(
                Some(id),
                None,
                format!(
                    "`{ROUND}` is the number of the round a called run is; give this another name"
                ),
            ));
        }
        if let Some(Node::Set { name, expr }) = flow.nodes.get(id)
            && let Ok(inspected) = irori_rules::inspect(expr, registry, &kinds)
        {
            match kinds.get(name.as_str()) {
                Some(kind)
                    if *kind != inspected.kind
                        && *kind != VarKind::Scalar
                        && inspected.kind != VarKind::Scalar =>
                {
                    problems.push(error(
                        Some(id),
                        None,
                        format!(
                            "`{name}` is set as {} here but as {} elsewhere; a variable has one type",
                            kind_word(inspected.kind),
                            kind_word(*kind)
                        ),
                    ));
                }
                _ => {
                    kinds.insert(name.as_str().to_owned(), inspected.kind);
                }
            }
        }
    }
    // What's set on every path to each node: the intersection over the paths coming in,
    // worked out until nothing changes, since wires may go round a circle. A node something
    // leads into starts from everything and only loses what some path doesn't set; one nothing
    // leads into (a trigger) has nothing set.
    let everything: BTreeSet<String> = flow
        .nodes
        .values()
        .filter_map(|node| match node {
            Node::Set { name, .. } => Some(name.as_str().to_owned()),
            _ => None,
        })
        .chain(called.keys().cloned())
        .collect();
    let set_after = |id: &NodeId, before: &BTreeSet<String>| {
        let mut set = before.clone();
        match flow.nodes.get(id) {
            Some(Node::Set { name, .. }) => {
                set.insert(name.as_str().to_owned());
            }
            Some(Node::Trigger {
                trigger: Trigger::Called {},
            }) => set.extend(called.keys().cloned()),
            _ => {}
        }
        set
    };
    let mut set_before: BTreeMap<&NodeId, BTreeSet<String>> = order
        .iter()
        .map(|id| {
            let fed = flow.wires.iter().any(|wire| &wire.to == id);
            (
                id,
                if fed {
                    everything.clone()
                } else {
                    BTreeSet::new()
                },
            )
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for id in order {
            let mut incoming = flow.wires.iter().filter(|wire| &wire.to == id).map(|wire| {
                let before = set_before.get(&wire.from.node).cloned().unwrap_or_default();
                set_after(&wire.from.node, &before)
            });
            let Some(first) = incoming.next() else {
                continue;
            };
            let before: BTreeSet<String> =
                incoming.fold(first, |all, set| all.intersection(&set).cloned().collect());
            if set_before.get(id) != Some(&before) {
                set_before.insert(id, before);
                changed = true;
            }
        }
    }
    for id in order {
        let Some(node) = flow.nodes.get(id) else {
            continue;
        };
        let mut before = set_before.get(id).cloned().unwrap_or_default();
        // A repeating step has its round.
        if let Node::Run {
            repeat: Some(_), ..
        } = node
        {
            before.insert(ROUND.to_owned());
        }
        for expr in node_exprs(node) {
            for name in irori_rules::vars_read(expr) {
                if !before.contains(&name) {
                    problems.push(error(
                        Some(id),
                        None,
                        if kinds.contains_key(&name) {
                            format!(
                                "var('{name}') is not set on every path that reaches here; set it \
                                 earlier on each of them"
                            )
                        } else {
                            format!("var('{name}') is never set in this flow")
                        },
                    ));
                }
            }
        }
    }
    kinds
}

fn kind_word(kind: VarKind) -> &'static str {
    match kind {
        VarKind::Bool => "true/false",
        VarKind::Number => "a number",
        VarKind::String => "text",
        VarKind::Scalar => "an attribute",
    }
}

/// Each node against the home: entities, kinds, services, capabilities, expressions.
fn check_home(
    flow: &Flow,
    registry: &impl RegistryView,
    vars: &BTreeMap<String, VarKind>,
    runs_the_home: bool,
    problems: &mut Vec<Problem>,
) {
    for (id, node) in &flow.nodes {
        if !runs_the_home {
            match node {
                Node::Trigger {
                    trigger: Trigger::Event { .. },
                } => problems.push(error(
                    Some(id),
                    None,
                    "only an owner's flow can wait for an event: events are not about any one room",
                )),
                Node::Call { entity, .. } if entity.kind().commands_need_owner() => {
                    problems.push(error(
                        Some(id),
                        None,
                        format!(
                            "only an owner can send commands to {entity}: it changes how the \
                             home is set up"
                        ),
                    ));
                }
                _ => {}
            }
        }
        let found = match node {
            Node::Trigger { trigger } => {
                if matches!(trigger, Trigger::Event { .. }) {
                    problems.push(warning(
                        Some(id),
                        None,
                        "no protocol sends events to this trigger, so it will not fire; use a \
                         state trigger on the button's event.* entity, or on the camera's \
                         detection binary sensor with to: true",
                    ));
                }
                irori_rules::check_trigger("trigger", trigger, registry)
            }
            Node::Gate { condition } => {
                irori_rules::check_condition("condition", condition, registry, vars)
            }
            Node::Switch { cases } => cases
                .iter()
                .enumerate()
                .flat_map(|(i, case)| {
                    irori_rules::check_condition(&format!("cases/{i}"), case, registry, vars)
                })
                .collect(),
            Node::Call {
                service,
                entity,
                data,
            } => {
                // A worked-out number stands in as three different ones from its field's
                // range. The entity's own range can be narrower (this lamp's colour
                // temperatures against any lamp's), and a stand-in refused for where it
                // happens to be says nothing about the flow: that refusal names the number, so
                // it differs between the three. What all three are told alike is real.
                let mut found = match data {
                    None => irori_rules::check_call("call", *service, entity, None, registry),
                    Some(data) => {
                        let [low, middle, high] = data.shapes(*service).map(|shape| {
                            irori_rules::check_call(
                                "call",
                                *service,
                                entity,
                                Some(&shape),
                                registry,
                            )
                        });
                        low.into_iter()
                            .filter(|problem| middle.contains(problem) && high.contains(problem))
                            .collect()
                    }
                };
                for (field, expr) in data.iter().flat_map(irori_flow_types::FlowCallData::exprs) {
                    let reason = match irori_rules::inspect(expr, registry, vars) {
                        Ok(inspected)
                            if matches!(inspected.kind, VarKind::Number | VarKind::Scalar) =>
                        {
                            continue;
                        }
                        Ok(inspected) => format!(
                            "{field} has to work out to a number, but this gives {}",
                            kind_word(inspected.kind)
                        ),
                        Err(reason) => reason,
                    };
                    found.push(irori_rules::Problem {
                        path: format!("data/{field}"),
                        reason,
                    });
                }
                found
            }
            Node::Set { expr, .. } => match irori_rules::inspect(expr, registry, vars) {
                Ok(_) => Vec::new(),
                Err(reason) => vec![irori_rules::Problem {
                    path: "expr".into(),
                    reason,
                }],
            },
            Node::Wait { until, .. } => irori_rules::check_wait("until", until, registry, vars),
            // A run's inputs are checked against the flow it runs, with the other flows.
            Node::Run {
                repeat: Some(Repeat::Until { until, .. }),
                ..
            } => irori_rules::check_condition("repeat/until", until, registry, vars),
            Node::Delay { .. } | Node::Join { .. } | Node::Stop { .. } | Node::Run { .. } => {
                Vec::new()
            }
        };
        for problem in found {
            // Variables are checked above, with the paths; don't say it twice.
            if problem.reason.starts_with("var(") {
                continue;
            }
            problems.push(Problem {
                severity: Severity::Error,
                node: Some(id.clone()),
                wire: None,
                field: Some(problem.path),
                message: problem.reason,
            });
        }
    }
}

/// A warning for every node that compares a number with an entity Irori converts: a sensor
/// whose device says °F is kept in °C, so a `70` written when it read °F now means 70 °C.
/// `native` is the unit each converted entity's device speaks, by entity.
pub fn converted(
    flow: &Flow,
    registry: &impl RegistryView,
    native: &BTreeMap<irori_types::EntityId, String>,
) -> Vec<Problem> {
    use irori_rules::TypedValue;
    if native.is_empty() {
        return Vec::new();
    }
    let said = |entity: &irori_types::EntityId, numbers: &[f64]| {
        let unit = native.get(entity)?;
        let numbers = numbers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(" and ");
        Some(format!(
            "{entity}'s device says {unit}, and Irori keeps it in °C: {numbers} here is °C. \
             Check the number still means what it did"
        ))
    };
    let number = |value: &TypedValue| match value {
        TypedValue::Number(n) => Some(*n),
        _ => None,
    };
    fn states<'a>(condition: &'a Condition, out: &mut Vec<&'a Condition>) {
        match condition {
            Condition::State { .. } => out.push(condition),
            Condition::All { conditions } | Condition::Any { conditions } => {
                for child in conditions {
                    states(child, out);
                }
            }
            Condition::Not { condition } => states(condition, out),
            _ => {}
        }
    }
    let mut problems = Vec::new();
    for (id, node) in &flow.nodes {
        let mut found: Vec<String> = Vec::new();
        match node {
            // One of its other values (a field) isn't the converted reading.
            Node::Trigger {
                trigger:
                    Trigger::State {
                        entity,
                        field: None,
                        from,
                        to,
                        above,
                        below,
                        ..
                    },
            } => {
                let numbers: Vec<f64> = above
                    .iter()
                    .chain(below)
                    .copied()
                    .chain(
                        from.iter()
                            .chain(to)
                            .flat_map(irori_rules::Values::iter)
                            .filter_map(number),
                    )
                    .collect();
                if !numbers.is_empty() {
                    found.extend(said(entity, &numbers));
                }
            }
            Node::Wait {
                until:
                    WaitUntil::State {
                        entity,
                        field: None,
                        is: Some(is),
                        ..
                    },
                ..
            } => found.extend(number(is).and_then(|n| said(entity, &[n]))),
            Node::Gate { .. } | Node::Switch { .. } => {
                let mut conditions = Vec::new();
                match node {
                    Node::Gate { condition } => states(condition, &mut conditions),
                    Node::Switch { cases } => {
                        for case in cases {
                            states(case, &mut conditions);
                        }
                    }
                    _ => {}
                }
                for condition in conditions {
                    if let Condition::State {
                        entity,
                        field: None,
                        is: Some(is),
                        ..
                    } = condition
                    {
                        found.extend(number(is).and_then(|n| said(entity, &[n])));
                    }
                }
            }
            _ => {}
        }
        for expr in node_exprs(node) {
            let Ok(inspected) = irori_rules::inspect(expr, registry, &every_var(flow)) else {
                continue;
            };
            for entity in inspected.ids {
                if let Some(unit) = native.get(&entity) {
                    found.push(format!(
                        "{entity}'s device reports {unit}, and Irori stores it in °C: the values \
                         it is compared with in `{}` are in °C. Check that they are still \
                         correct",
                        expr.as_str()
                    ));
                }
            }
        }
        found.dedup();
        problems.extend(
            found
                .into_iter()
                .map(|message| warning(Some(id), None, message)),
        );
    }
    problems
}

/// Every entity the flow reads or acts on: its triggers', conditions', waits' and calls'
/// entities, and what its expressions read. For the "why didn't it fire?" timeline and backtests.
pub fn watched(flow: &Flow, registry: &impl RegistryView) -> BTreeSet<irori_types::EntityId> {
    let mut out = BTreeSet::new();
    for node in flow.nodes.values() {
        match node {
            Node::Trigger {
                trigger: Trigger::State { entity, .. },
            }
            | Node::Call { entity, .. } => {
                out.insert(entity.clone());
            }
            Node::Gate { condition }
            | Node::Run {
                repeat:
                    Some(Repeat::Until {
                        until: condition, ..
                    }),
                ..
            } => watched_condition(condition, &mut out),
            Node::Switch { cases } => {
                for case in cases {
                    watched_condition(case, &mut out);
                }
            }
            Node::Wait {
                until: WaitUntil::State { entity, .. },
                ..
            } => {
                out.insert(entity.clone());
            }
            _ => {}
        }
        for expr in node_exprs(node) {
            if let Ok(inspected) = irori_rules::inspect(expr, registry, &every_var(flow)) {
                out.extend(inspected.ids);
            }
        }
    }
    out
}

fn watched_condition(condition: &Condition, out: &mut BTreeSet<irori_types::EntityId>) {
    match condition {
        Condition::State { entity, .. } => {
            out.insert(entity.clone());
        }
        Condition::All { conditions } | Condition::Any { conditions } => {
            for child in conditions {
                watched_condition(child, out);
            }
        }
        Condition::Not { condition } => watched_condition(condition, out),
        _ => {}
    }
}

/// Every variable the flow sets, loosely typed: enough to read its expressions' entities.
fn every_var(flow: &Flow) -> BTreeMap<String, VarKind> {
    flow.nodes
        .values()
        .filter_map(|node| match node {
            Node::Set { name, .. } => Some((name.as_str().to_owned(), VarKind::Scalar)),
            _ => None,
        })
        .chain(called_vars(flow))
        .chain(repeats(flow).then(|| (ROUND.to_owned(), VarKind::Number)))
        .collect()
}

/// Whether a `run` step in the flow repeats: then `var('round')` is its round, in that step's
/// inputs and `until`.
fn repeats(flow: &Flow) -> bool {
    flow.nodes.values().any(|node| {
        matches!(
            node,
            Node::Run {
                repeat: Some(_),
                ..
            }
        )
    })
}
