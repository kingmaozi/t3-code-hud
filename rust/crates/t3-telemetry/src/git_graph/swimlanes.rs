//! Swimlane commit-graph layout computation and `git log --format=%D` ref badge parsing.

use super::types::{
    GitCommit, GitRef, GitRefKind, ParentConnection, ParentConnectionKind, SwimlaneLayout,
};

/// Computes Git Graph swimlane assignments and parent edge connections.
#[must_use]
pub fn build_swimlanes(mut commits: Vec<GitCommit>) -> SwimlaneLayout {
    let mut lanes: Vec<Option<String>> = Vec::new();
    let mut max_lanes: usize = 1;

    for commit in &mut commits {
        let mut incoming_lanes = Vec::new();
        let mut found_lane: Option<usize> = None;

        for (i, slot) in lanes.iter().enumerate() {
            if slot.as_deref() == Some(commit.hash.as_str()) {
                if found_lane.is_none() {
                    found_lane = Some(i);
                }
                incoming_lanes.push(i);
            }
        }

        let lane = match found_lane {
            Some(idx) => idx,
            None => match lanes.iter().position(Option::is_none) {
                Some(empty_idx) => {
                    lanes[empty_idx] = Some(commit.hash.clone());
                    empty_idx
                }
                None => {
                    let idx = lanes.len();
                    lanes.push(Some(commit.hash.clone()));
                    idx
                }
            },
        };

        let mut pass_through_lanes = Vec::new();
        for (i, slot) in lanes.iter().enumerate() {
            if let Some(h) = slot.as_deref()
                && h != commit.hash.as_str()
            {
                pass_through_lanes.push(i);
            }
        }

        for (i, slot) in lanes.iter_mut().enumerate() {
            if i != lane && slot.as_deref() == Some(commit.hash.as_str()) {
                *slot = None;
            }
        }

        let mut parent_connections = Vec::new();
        if commit.parents.is_empty() {
            if let Some(slot) = lanes.get_mut(lane) {
                *slot = None;
            }
        } else {
            let first_parent = &commit.parents[0];
            let existing_first = lanes
                .iter()
                .position(|slot| slot.as_deref() == Some(first_parent.as_str()));

            if let Some(ef) = existing_first
                && ef != lane
            {
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: ef,
                    kind: ParentConnectionKind::MergeInto,
                });
                if let Some(slot) = lanes.get_mut(lane) {
                    *slot = None;
                }
            } else {
                if let Some(slot) = lanes.get_mut(lane) {
                    *slot = Some(first_parent.clone());
                }
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: lane,
                    kind: ParentConnectionKind::Primary,
                });
            }

            for parent_hash in &commit.parents[1..] {
                let p_lane = match lanes
                    .iter()
                    .position(|slot| slot.as_deref() == Some(parent_hash.as_str()))
                {
                    Some(idx) => idx,
                    None => match lanes.iter().position(Option::is_none) {
                        Some(empty_idx) => {
                            lanes[empty_idx] = Some(parent_hash.clone());
                            empty_idx
                        }
                        None => {
                            let idx = lanes.len();
                            lanes.push(Some(parent_hash.clone()));
                            idx
                        }
                    },
                };
                parent_connections.push(ParentConnection {
                    from_lane: lane,
                    to_lane: p_lane,
                    kind: ParentConnectionKind::BranchParent,
                });
            }
        }

        while lanes.last().is_some_and(Option::is_none) {
            lanes.pop();
        }
        if lanes.len() > max_lanes {
            max_lanes = lanes.len();
        }
        if lane + 1 > max_lanes {
            max_lanes = lane + 1;
        }

        commit.lane = lane;
        commit.incoming_lanes = incoming_lanes;
        commit.pass_through_lanes = pass_through_lanes;
        commit.parent_connections = parent_connections;
    }

    SwimlaneLayout { commits, max_lanes }
}

/// Parses `git log --format=%D` decoration strings, filtering out internal `refs/t3/*` snapshots.
#[must_use]
pub fn parse_refs(decorate_str: &str) -> Vec<GitRef> {
    if decorate_str.trim().is_empty() {
        return Vec::new();
    }
    decorate_str
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            if let Some(rest) = raw.strip_prefix("HEAD -> ") {
                GitRef {
                    kind: GitRefKind::Head,
                    label: rest.trim().to_owned(),
                    is_head: true,
                }
            } else if raw == "HEAD" {
                GitRef {
                    kind: GitRefKind::Head,
                    label: "HEAD".to_owned(),
                    is_head: true,
                }
            } else if let Some(rest) = raw.strip_prefix("tag: ") {
                GitRef {
                    kind: GitRefKind::Tag,
                    label: rest.trim().to_owned(),
                    is_head: false,
                }
            } else if raw.contains('/') {
                GitRef {
                    kind: GitRefKind::Remote,
                    label: raw.to_owned(),
                    is_head: false,
                }
            } else {
                GitRef {
                    kind: GitRefKind::Branch,
                    label: raw.to_owned(),
                    is_head: false,
                }
            }
        })
        .filter(|r| !r.label.starts_with("refs/t3/") && !r.label.contains("t3/checkpoint"))
        .collect()
}
