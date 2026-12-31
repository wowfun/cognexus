use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphBudgetLimits {
    pub max_nodes: usize,
    pub max_edges: usize,
    pub max_bytes: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGraphNode {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default)]
    pub degree: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGraphEdge {
    pub source: String,
    pub target: String,
    pub kind: String,
    #[serde(default = "default_one")]
    pub count: usize,
}

fn default_one() -> usize {
    1
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayGraphPayload {
    pub status: String,
    pub partial: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_id: Option<String>,
    pub total_nodes: usize,
    pub total_edges: usize,
    pub nodes: Vec<DisplayGraphNode>,
    pub edges: Vec<DisplayGraphEdge>,
}

/// Deterministic display-graph budget pruner:
/// - When `current_id` is `Some(focus_id)`: seeds strictly from `focus_id` and expands outward via
///   degree-prioritized BFS so 100% of the node/edge/byte budget stays inside `focus_id`'s
///   connected neighborhood without injecting disconnected global hubs.
/// - When `current_id` is `None`: uses multi-hub round-robin + inter-hub bridge backbone pruning
///   for connected global graph overviews.
pub fn prune_display_graph(
    raw_nodes: &[DisplayGraphNode],
    raw_edges: &[DisplayGraphEdge],
    limits: GraphBudgetLimits,
    current_id: Option<&str>,
) -> DisplayGraphPayload {
    let mut sorted_nodes = raw_nodes.to_vec();
    let already_sorted_unique = sorted_nodes.windows(2).all(|w| w[0].id < w[1].id);
    if !already_sorted_unique {
        sorted_nodes.sort_by(|a, b| a.id.cmp(&b.id));
        sorted_nodes.dedup_by(|a, b| a.id == b.id);
    }
    let n_count = sorted_nodes.len();

    let id_to_idx: HashMap<&str, usize> = sorted_nodes
        .iter()
        .enumerate()
        .map(|(i, n)| (n.id.as_str(), i))
        .collect();

    // Normalize once so totals and every byte-budget probe use the same graph.
    let mut indexed_edges: Vec<_> = raw_edges
        .iter()
        .filter_map(|edge| {
            Some((
                *id_to_idx.get(edge.source.as_str())?,
                *id_to_idx.get(edge.target.as_str())?,
                edge,
            ))
        })
        .collect();
    let total_nodes = n_count;
    let total_edges = indexed_edges.len();
    if total_nodes == 0 || limits.max_nodes == 0 || limits.max_bytes < 64 {
        return stats_only_payload(current_id, total_nodes, total_edges);
    }
    indexed_edges
        .sort_by_key(|&(u, v, edge)| (std::cmp::Reverse(edge.count), u, v, edge.kind.as_str()));

    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n_count];
    for &(u, v, _) in &indexed_edges {
        if u != v {
            adj[u].push(v);
            adj[v].push(u);
        }
    }
    let current_idx = current_id.and_then(|cid| id_to_idx.get(cid).copied());

    let mut degrees = vec![0usize; n_count];
    for (i, nbrs) in adj.iter_mut().enumerate() {
        nbrs.sort_unstable();
        nbrs.dedup();
        degrees[i] = nbrs.len();
    }

    // Fast path when the entire input graph fits all three budgets (and, for focused graphs,
    // contains no disconnected components outside `focus_idx`'s neighborhood).
    if n_count <= limits.max_nodes && total_edges <= limits.max_edges {
        let focus_all_connected = match current_idx {
            None => true,
            Some(focus_idx) => component_size(&adj, focus_idx) == n_count,
        };
        if focus_all_connected {
            let nodes_with_deg: Vec<DisplayGraphNode> = sorted_nodes
                .iter()
                .enumerate()
                .map(|(i, n)| {
                    let mut cloned = n.clone();
                    cloned.degree = degrees[i];
                    cloned
                })
                .collect();
            let full = DisplayGraphPayload {
                status: "complete".to_string(),
                partial: false,
                current_id: current_idx.map(|i| sorted_nodes[i].id.clone()),
                total_nodes,
                total_edges,
                nodes: nodes_with_deg,
                edges: indexed_edges
                    .iter()
                    .map(|&(_, _, edge)| edge.clone())
                    .collect(),
            };
            if fits_byte_budget(&full, limits.max_bytes) {
                return full;
            }
        }
    }

    let cap = limits.max_nodes.min(n_count);
    let mut priority_order: Vec<usize> = Vec::with_capacity(cap);

    if let Some(focus_idx) = current_idx {
        // Strict focus-rooted degree-prioritized BFS expansion: every prefix `priority_order[..k]`
        // remains connected to `focus_idx`.
        let mut is_selected = vec![false; n_count];
        let mut bfs = VecDeque::new();
        is_selected[focus_idx] = true;
        priority_order.push(focus_idx);
        bfs.push_back(focus_idx);

        while let Some(curr) = bfs.pop_front() {
            if priority_order.len() >= cap {
                break;
            }
            let mut nbrs = adj[curr].clone();
            nbrs.sort_by(|&a, &b| degrees[b].cmp(&degrees[a]).then_with(|| a.cmp(&b)));
            for nbr in nbrs {
                if !is_selected[nbr] {
                    is_selected[nbr] = true;
                    priority_order.push(nbr);
                    bfs.push_back(nbr);
                    if priority_order.len() >= cap {
                        break;
                    }
                }
            }
        }
    } else {
        let mut ranked: Vec<usize> = (0..n_count).collect();
        ranked.sort_by(|&a, &b| degrees[b].cmp(&degrees[a]).then_with(|| a.cmp(&b)));

        let k_seeds = (cap / 4).clamp(1, 8).min(ranked.len());
        let seeds = &ranked[..k_seeds];

        let mut is_selected = vec![false; n_count];

        for &s in seeds {
            if priority_order.len() < cap && !is_selected[s] {
                is_selected[s] = true;
                priority_order.push(s);
            }
        }

        // Preserve shortest-path bridge chains between seed hubs (up to 4 hops),
        // reusing a single scratch buffer across all seed pairs.
        let mut scratch = BfsScratch::new(n_count);
        for i in 0..seeds.len() {
            for j in (i + 1)..seeds.len() {
                if let Some(path) = shortest_path_idx(&adj, seeds[i], seeds[j], 4, &mut scratch) {
                    let newly_needed = path.iter().filter(|&&idx| !is_selected[idx]).count();
                    if priority_order.len() + newly_needed <= cap {
                        for idx in path {
                            if !is_selected[idx] {
                                is_selected[idx] = true;
                                priority_order.push(idx);
                            }
                        }
                    }
                }
            }
        }

        // Round-robin 1-hop expansion across seeds ordered by `(neighbor_degree DESC, idx ASC)`
        let mut queues: Vec<VecDeque<usize>> = seeds
            .iter()
            .map(|&s| {
                let mut nbrs = adj[s].clone();
                nbrs.sort_by(|&a, &b| degrees[b].cmp(&degrees[a]).then_with(|| a.cmp(&b)));
                VecDeque::from(nbrs)
            })
            .collect();

        let mut progressed = true;
        while priority_order.len() < cap && progressed {
            progressed = false;
            for q in &mut queues {
                while let Some(cand) = q.pop_front() {
                    if !is_selected[cand] {
                        is_selected[cand] = true;
                        priority_order.push(cand);
                        progressed = true;
                        break;
                    }
                }
                if priority_order.len() >= cap {
                    break;
                }
            }
        }

        for &idx in &ranked {
            if priority_order.len() >= cap {
                break;
            }
            if !is_selected[idx] {
                is_selected[idx] = true;
                priority_order.push(idx);
            }
        }
    }

    let build_k = |keep_count: usize| -> DisplayGraphPayload {
        let mut keep_mask = vec![false; n_count];
        for &idx in &priority_order[..keep_count] {
            keep_mask[idx] = true;
        }
        let nodes: Vec<DisplayGraphNode> = (0..n_count)
            .filter(|&i| keep_mask[i])
            .map(|i| {
                let mut cloned = sorted_nodes[i].clone();
                cloned.degree = degrees[i];
                cloned
            })
            .collect();

        let edges = select_edges(&indexed_edges, &keep_mask, limits.max_edges);

        let is_partial = nodes.len() < total_nodes || edges.len() < total_edges;
        DisplayGraphPayload {
            status: if is_partial {
                "partial".to_string()
            } else {
                "complete".to_string()
            },
            partial: is_partial,
            current_id: current_idx
                .filter(|&i| keep_mask[i])
                .map(|i| sorted_nodes[i].id.clone()),
            total_nodes,
            total_edges,
            nodes,
            edges,
        }
    };

    if priority_order.is_empty() {
        return stats_only_payload(current_id, total_nodes, total_edges);
    }

    let full_cap_payload = build_k(priority_order.len());
    if fits_byte_budget(&full_cap_payload, limits.max_bytes) {
        return full_cap_payload;
    }

    // Binary search for approximately largest prefix `1..priority_order.len()` fitting `limits.max_bytes`
    let mut lo = 1usize;
    let mut hi = priority_order.len() - 1;
    let mut best: Option<DisplayGraphPayload> = None;

    while lo <= hi {
        let mid = lo + (hi - lo) / 2;
        let cand = build_k(mid);
        if fits_byte_budget(&cand, limits.max_bytes) {
            best = Some(cand);
            lo = mid + 1;
        } else if mid == 1 {
            break;
        } else {
            hi = mid - 1;
        }
    }

    best.unwrap_or_else(|| stats_only_payload(current_id, total_nodes, total_edges))
}

fn component_size(adj: &[Vec<usize>], start: usize) -> usize {
    let mut visited = vec![false; adj.len()];
    let mut queue = VecDeque::new();
    visited[start] = true;
    queue.push_back(start);
    let mut count = 1usize;
    while let Some(cur) = queue.pop_front() {
        for &nb in &adj[cur] {
            if !visited[nb] {
                visited[nb] = true;
                count += 1;
                queue.push_back(nb);
            }
        }
    }
    count
}

fn stats_only_payload(
    current_id: Option<&str>,
    total_nodes: usize,
    total_edges: usize,
) -> DisplayGraphPayload {
    DisplayGraphPayload {
        status: "stats_only".to_string(),
        partial: total_nodes > 0,
        current_id: current_id.map(str::to_string),
        total_nodes,
        total_edges,
        nodes: Vec::new(),
        edges: Vec::new(),
    }
}

struct BfsScratch {
    seen_gen: Vec<u32>,
    parent: Vec<usize>,
    cur_gen: u32,
    queue: VecDeque<(usize, usize)>,
}

impl BfsScratch {
    fn new(size: usize) -> Self {
        Self {
            seen_gen: vec![0; size],
            parent: vec![0; size],
            cur_gen: 0,
            queue: VecDeque::new(),
        }
    }

    fn next_gen(&mut self) -> u32 {
        self.cur_gen = self.cur_gen.wrapping_add(1);
        if self.cur_gen == 0 {
            self.seen_gen.fill(0);
            self.cur_gen = 1;
        }
        self.queue.clear();
        self.cur_gen
    }
}

fn shortest_path_idx(
    adj: &[Vec<usize>],
    start: usize,
    goal: usize,
    max_hops: usize,
    scratch: &mut BfsScratch,
) -> Option<Vec<usize>> {
    if start == goal {
        return Some(vec![start]);
    }
    let g = scratch.next_gen();
    scratch.seen_gen[start] = g;
    scratch.queue.push_back((start, 0));

    while let Some((curr, dist)) = scratch.queue.pop_front() {
        if dist >= max_hops {
            continue;
        }
        for &nbr in &adj[curr] {
            if scratch.seen_gen[nbr] != g {
                scratch.seen_gen[nbr] = g;
                scratch.parent[nbr] = curr;
                if nbr == goal {
                    let mut path = vec![goal];
                    let mut cur = goal;
                    while cur != start {
                        let p = scratch.parent[cur];
                        path.push(p);
                        cur = p;
                    }
                    path.reverse();
                    return Some(path);
                }
                scratch.queue.push_back((nbr, dist + 1));
            }
        }
    }
    None
}

/// Reserve a maximum spanning forest before spending the remaining slots on
/// redundant edges. Preserve the original weight order in the payload.
fn select_edges(
    indexed: &[(usize, usize, &DisplayGraphEdge)],
    keep: &[bool],
    limit: usize,
) -> Vec<DisplayGraphEdge> {
    if limit == 0 {
        return Vec::new();
    }
    let candidates = indexed
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, (u, v, _))| keep[u] && keep[v]);
    if indexed.len() <= limit {
        return candidates.map(|(_, (_, _, edge))| edge.clone()).collect();
    }

    let mut parents: Vec<_> = (0..keep.len()).collect();
    let mut forest = Vec::new();
    let mut extra = Vec::new();
    for (index, (u, v, _)) in candidates {
        let left = component_root(&mut parents, u);
        let right = component_root(&mut parents, v);
        if left != right {
            parents[left] = right;
            forest.push(index);
            if forest.len() == limit {
                break;
            }
        } else if extra.len() < limit {
            extra.push(index);
        }
    }
    forest.extend(extra.into_iter().take(limit - forest.len()));
    forest.sort_unstable();
    forest.into_iter().map(|i| indexed[i].2.clone()).collect()
}

fn component_root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Computes the exact UTF-8 JSON byte length of `payload` without allocating a serialized buffer.
fn fits_byte_budget(payload: &DisplayGraphPayload, max_bytes: usize) -> bool {
    serialized_byte_len(payload) <= max_bytes
}

pub fn serialized_byte_len(payload: &DisplayGraphPayload) -> usize {
    let mut counter = ByteCounter(0);
    if serde_json::to_writer(&mut counter, payload).is_ok() {
        counter.0
    } else {
        usize::MAX
    }
}
