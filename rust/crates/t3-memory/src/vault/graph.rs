//! Iterative Tarjan: deep dependency chains cannot exhaust the process stack.
use super::knowledge::Fact;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use t3_core::{T3Error, T3Result};
use t3_protocol::memory::ExportSpecRequest;

fn tarjan(adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = adj.len();
    let mut indices = vec![None; n];
    let mut low = vec![0; n];
    let mut active = vec![false; n];
    let mut stack = Vec::new();
    let mut components = Vec::new();
    let mut index = 0;
    for start in 0..n {
        if indices[start].is_some() {
            continue;
        }
        let mut frames = vec![(start, 0)];
        while let Some((v, i)) = frames.pop() {
            if indices[v].is_none() {
                indices[v] = Some(index);
                low[v] = index;
                index += 1;
                active[v] = true;
                stack.push(v);
            }
            if let Some(&w) = adj[v].get(i) {
                frames.push((v, i + 1));
                if let Some(k) = indices[w] {
                    if active[w] {
                        low[v] = low[v].min(k)
                    }
                } else {
                    frames.push((w, 0))
                }
                continue;
            }
            if Some(low[v]) == indices[v] {
                let mut component = Vec::new();
                while let Some(w) = stack.pop() {
                    active[w] = false;
                    component.push(w);
                    if w == v {
                        break;
                    }
                }
                component.sort_unstable();
                components.push(component);
            }
            if let Some(&(parent, _)) = frames.last() {
                low[parent] = low[parent].min(low[v]);
            }
        }
    }
    components
}

pub(super) fn select<'a>(
    facts: &'a [Fact],
    req: &ExportSpecRequest,
) -> T3Result<Vec<Vec<&'a str>>> {
    let names: Vec<_> = facts
        .iter()
        .map(|f| f.subsystem.as_str())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ids: BTreeMap<_, _> = names.iter().enumerate().map(|(i, s)| (*s, i)).collect();
    let by_id: BTreeMap<_, _> = facts
        .iter()
        .map(|f| (&f.id, ids[f.subsystem.as_str()]))
        .collect();
    let mut adj = vec![vec![]; names.len()];
    for f in facts {
        for (kind, to) in &f.edges {
            if matches!(kind.as_str(), "depends_on" | "subsystem_link")
                && let Some(&target) = by_id.get(to)
            {
                adj[by_id[&f.id]].push(target);
            }
        }
    }
    let components = tarjan(&adj);
    let mut which = vec![0; names.len()];
    for (i, group) in components.iter().enumerate() {
        for &v in group {
            which[v] = i;
        }
    }
    let mut seen = BTreeSet::new();
    if let Some(s) = req.subsystem.as_deref() {
        let Some(&start) = ids.get(s) else {
            return Err(T3Error::Protocol("unknown subsystem".into()));
        };
        let depth = if req.include_transitive {
            req.max_depth.unwrap_or(3)
        } else {
            0
        };
        let mut queue = VecDeque::from([(which[start], 0)]);
        seen.insert(which[start]);
        while let Some((group, d)) = queue.pop_front() {
            if d >= depth {
                continue;
            }
            for &v in &components[group] {
                for &w in &adj[v] {
                    if seen.insert(which[w]) {
                        queue.push_back((which[w], d + 1))
                    }
                }
            }
        }
    } else {
        seen.extend(0..components.len())
    }
    Ok(seen
        .into_iter()
        .map(|i| components[i].iter().map(|&v| names[v]).collect())
        .collect())
}
