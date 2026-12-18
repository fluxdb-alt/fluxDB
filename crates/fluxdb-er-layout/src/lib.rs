//! ER 关系图分层布局（Sugiyama）。
//!
//! 纯拓扑与几何计算，不依赖 UI、数据库或连接器。调用方提供表名、实际卡片尺寸与
//! 有向边（引用方 → 被引用方）；输出表名 → (世界 x, 世界 y, 连通分量序号)。
//! 被引用方靠左、引用方靠右；环用强连通分量压缩后同层排布；长边插入虚拟节点参与
//! 重心排序以减少交叉；连通分量按行紧凑打包，孤立表在底部网格排列。

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

/// 默认卡片宽度（调用方未显式给尺寸时的兜底）。
pub const ER_CARD_W: f32 = 252.0;
/// 默认卡片最大高度（调用方未显式给尺寸时的兜底）。
pub const ER_CARD_H_MAX: f32 = 300.0;
/// 布局原点留白。
const ORIGIN: f32 = 64.0;
/// 相邻层水平间距（为连线通道留空间）。
const LAYER_GAP: f32 = 96.0;
/// 同层卡片垂直间距。
const NODE_GAP: f32 = 40.0;
/// 连通分量之间的间距。
const COMPONENT_GAP: f32 = 96.0;
/// 孤立表网格间距。
const ISOLATED_GAP: f32 = 40.0;
/// 重心排序迭代轮数（固定常数，保证复杂度有界）。
const ORDER_SWEEPS: usize = 4;
/// 虚拟节点插入上限，超长链/超大图退化为仅按真实节点布局，避免内存爆炸。
const MAX_DUMMY_NODES: usize = 20_000;

/// 布局输入节点。
#[derive(Clone, Copy, Debug)]
pub struct LayoutNode<'a> {
    pub name: &'a str,
    pub width: f32,
    pub height: f32,
}

/// 布局输入边（from 引用 to；被引用方 to 位于更左层）。
#[derive(Clone, Copy, Debug)]
pub struct LayoutEdge<'a> {
    pub from: &'a str,
    pub to: &'a str,
}

/// 关系布局结果：表名 → (世界 x, 世界 y, 连通分量序号)。
/// 分量序号供 UI 稳定取色；-1 表示孤立表。
pub type ErLayoutResult = BTreeMap<String, (f32, f32, i32)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Item {
    Real(usize),
    Dummy(usize),
}

impl Item {
    fn height(self, nodes: &[LayoutNode<'_>]) -> f32 {
        match self {
            Item::Real(i) => nodes[i].height.max(1.0),
            Item::Dummy(_) => 0.0,
        }
    }

    fn width(self, nodes: &[LayoutNode<'_>]) -> f32 {
        match self {
            Item::Real(i) => nodes[i].width.max(1.0),
            Item::Dummy(_) => 0.0,
        }
    }
}

struct ComponentLayout {
    positions: Vec<(usize, f32, f32)>,
    width: f32,
    height: f32,
}

/// 计算关系布局。输入表按名称去重（后出现者忽略），边两端不在表集内或自环不参与分层。
pub fn er_relation_layout(nodes: &[LayoutNode<'_>], edges: &[LayoutEdge<'_>]) -> ErLayoutResult {
    // 名称 → 内部下标；保持调用方输入顺序用于稳定输出。
    let mut names: Vec<&str> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    let mut owned_nodes: Vec<LayoutNode<'_>> = Vec::new();
    for node in nodes {
        if index.contains_key(node.name) {
            continue;
        }
        let idx = names.len();
        index.insert(node.name, idx);
        names.push(node.name);
        let width = if node.width.is_finite() && node.width > 0.0 {
            node.width
        } else {
            ER_CARD_W
        };
        let height = if node.height.is_finite() && node.height > 0.0 {
            node.height
        } else {
            ER_CARD_H_MAX
        };
        owned_nodes.push(LayoutNode {
            name: node.name,
            width,
            height,
        });
    }
    let n = owned_nodes.len();
    if n == 0 {
        return BTreeMap::new();
    }

    // 去重后的有向边与无向邻接；只保留两端存在且非自环的边。
    let mut directed: Vec<(usize, usize)> = Vec::new();
    let mut seen_edges: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut undirected: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut has_edge = vec![false; n];
    for edge in edges {
        let (Some(&from), Some(&to)) = (index.get(edge.from), index.get(edge.to)) else {
            continue;
        };
        if from == to {
            continue;
        }
        has_edge[from] = true;
        has_edge[to] = true;
        if seen_edges.insert((from, to)) {
            directed.push((from, to));
            undirected[from].push(to);
            undirected[to].push(from);
        }
    }
    for neighbors in &mut undirected {
        neighbors.sort_unstable();
        neighbors.dedup();
    }

    // 无向连通分量（只含有边的表），按输入顺序发现、邻居升序，结果确定。
    let mut visited = vec![false; n];
    let mut components: Vec<Vec<usize>> = Vec::new();
    for start in 0..n {
        if visited[start] || !has_edge[start] {
            continue;
        }
        let mut comp = Vec::new();
        let mut stack = vec![start];
        visited[start] = true;
        while let Some(cur) = stack.pop() {
            comp.push(cur);
            for &next in undirected[cur].iter().rev() {
                if !visited[next] {
                    visited[next] = true;
                    stack.push(next);
                }
            }
        }
        comp.sort_unstable();
        components.push(comp);
    }

    // 先求每个分量内部相对布局，再按行紧凑打包。
    let mut laid: Vec<ComponentLayout> = Vec::with_capacity(components.len());
    for comp in &components {
        laid.push(lay_out_component(comp, &directed, &owned_nodes));
    }
    let total_area: f32 = laid.iter().map(|c| c.width * c.height).sum();
    let max_w = laid.iter().map(|c| c.width).fold(0.0f32, f32::max);
    let target_row_w = (total_area.sqrt() * 1.6).max(max_w).max(1200.0);

    let mut result = ErLayoutResult::new();
    let mut cursor_x = ORIGIN;
    let mut cursor_y = ORIGIN;
    let mut row_h = 0.0f32;
    let mut max_used_x = ORIGIN;
    for (cid, layout) in laid.iter().enumerate() {
        if cursor_x > ORIGIN && cursor_x + layout.width > ORIGIN + target_row_w {
            cursor_x = ORIGIN;
            cursor_y += row_h + COMPONENT_GAP;
            row_h = 0.0;
        }
        for &(node_idx, x, y) in &layout.positions {
            result.insert(
                names[node_idx].to_string(),
                (cursor_x + x, cursor_y + y, cid as i32),
            );
        }
        cursor_x += layout.width + COMPONENT_GAP;
        row_h = row_h.max(layout.height);
        max_used_x = max_used_x.max(cursor_x - COMPONENT_GAP);
    }

    // 孤立表：关联分量下方的紧凑网格。
    let isolated: Vec<usize> = (0..n).filter(|&i| !has_edge[i]).collect();
    if !isolated.is_empty() {
        let grid_y = if components.is_empty() {
            ORIGIN
        } else {
            cursor_y + row_h + COMPONENT_GAP
        };
        let grid_w = max_w.max(1200.0).max(max_used_x - ORIGIN);
        let mut x = ORIGIN;
        let mut y = grid_y;
        let mut line_h = 0.0f32;
        for &idx in &isolated {
            let node = &owned_nodes[idx];
            if x > ORIGIN && x + node.width > ORIGIN + grid_w {
                x = ORIGIN;
                y += line_h + ISOLATED_GAP;
                line_h = 0.0;
            }
            result.insert(names[idx].to_string(), (x, y, -1));
            x += node.width + ISOLATED_GAP;
            line_h = line_h.max(node.height);
        }
    }
    result
}

/// 对一个连通分量做 Sugiyama 分层布局，返回相对坐标（左上为 0,0）。
fn lay_out_component(
    comp: &[usize],
    all_edges: &[(usize, usize)],
    nodes: &[LayoutNode<'_>],
) -> ComponentLayout {
    let comp_set: BTreeSet<usize> = comp.iter().copied().collect();
    let mut adj: HashMap<usize, Vec<usize>> = comp.iter().map(|&i| (i, Vec::new())).collect();
    for &(from, to) in all_edges {
        if comp_set.contains(&from)
            && comp_set.contains(&to)
            && let Some(list) = adj.get_mut(&from)
        {
            list.push(to);
        }
    }
    for list in adj.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    let sccs = kosaraju_scc(comp, &adj);
    let mut scc_of: HashMap<usize, usize> = HashMap::new();
    for (sid, group) in sccs.iter().enumerate() {
        for &node in group {
            scc_of.insert(node, sid);
        }
    }

    // 压缩环后的 DAG：from_scc → to_scc。
    let mut dag: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); sccs.len()];
    for (&from, targets) in &adj {
        let fs = scc_of[&from];
        for &to in targets {
            let ts = scc_of[&to];
            if fs != ts {
                dag[fs].insert(ts);
            }
        }
    }

    // 逆拓扑最长路径：被引用 sink 层号 0，引用方层号递增（靠右）。
    let mut indeg = vec![0usize; sccs.len()];
    for targets in &dag {
        for &t in targets {
            indeg[t] += 1;
        }
    }
    let mut queue: VecDeque<usize> = (0..sccs.len()).filter(|&s| indeg[s] == 0).collect();
    let mut topo = Vec::with_capacity(sccs.len());
    while let Some(s) = queue.pop_front() {
        topo.push(s);
        for &t in &dag[s] {
            indeg[t] -= 1;
            if indeg[t] == 0 {
                queue.push_back(t);
            }
        }
    }
    let mut rank = vec![0usize; sccs.len()];
    for &s in topo.iter().rev() {
        let mut max_rank = 0usize;
        for &t in &dag[s] {
            max_rank = max_rank.max(rank[t] + 1);
        }
        rank[s] = max_rank;
    }
    let node_rank: HashMap<usize, usize> = comp.iter().map(|&i| (i, rank[scc_of[&i]])).collect();
    let max_rank = node_rank.values().copied().max().unwrap_or(0);

    // 每层初始项：真实节点按名称（输入顺序稳定）放入所属层。
    let mut layers: Vec<Vec<Item>> = vec![Vec::new(); max_rank + 1];
    for &node in comp {
        layers[node_rank[&node]].push(Item::Real(node));
    }
    for layer in &mut layers {
        layer.sort_by_key(|item| match item {
            Item::Real(i) => nodes[*i].name.to_string(),
            Item::Dummy(i) => format!("\u{7f}{i}"),
        });
    }

    // 相邻层连接：长边插入虚拟节点链，用于重心排序。
    let mut neighbors: HashMap<Item, Vec<Item>> = HashMap::new();
    let mut dummy_count = 0usize;
    let mut dummy_limit_reached = false;
    let mut add_adj = |a: Item, b: Item| {
        neighbors.entry(a).or_default().push(b);
        neighbors.entry(b).or_default().push(a);
    };
    for &from in comp {
        let Some(targets) = adj.get(&from) else {
            continue;
        };
        for &to in targets {
            let (Some(&fr), Some(&tr)) = (node_rank.get(&from), node_rank.get(&to)) else {
                continue;
            };
            if fr <= tr {
                continue;
            }
            let span = fr - tr - 1;
            if span == 0 {
                add_adj(Item::Real(from), Item::Real(to));
                continue;
            }
            if dummy_limit_reached || dummy_count + span > MAX_DUMMY_NODES {
                dummy_limit_reached = true;
                continue;
            }
            let mut high = Item::Real(from);
            for layer_idx in (tr + 1..=fr - 1).rev() {
                let dummy = Item::Dummy(dummy_count);
                dummy_count += 1;
                layers[layer_idx].push(dummy);
                add_adj(high, dummy);
                high = dummy;
            }
            add_adj(high, Item::Real(to));
        }
    }
    for list in neighbors.values_mut() {
        list.sort_unstable();
        list.dedup();
    }

    // 重心法排序：左→右、右→左交替扫描，减少相邻层交叉。
    for _ in 0..ORDER_SWEEPS {
        for layer_idx in 1..=max_rank {
            reorder_layer(layer_idx, layer_idx - 1, &mut layers, &neighbors);
        }
        for layer_idx in (0..max_rank).rev() {
            reorder_layer(layer_idx, layer_idx + 1, &mut layers, &neighbors);
        }
    }

    // 纵向位置：先按顺序紧凑堆叠，再用相邻层平均中心做保序最小二乘调整。
    let mut center: HashMap<Item, f32> = HashMap::new();
    for layer in &layers {
        let mut cursor = 0.0f32;
        for &item in layer {
            let h = item.height(nodes);
            center.insert(item, cursor + h / 2.0);
            cursor += h + NODE_GAP;
        }
    }
    for _ in 0..ORDER_SWEEPS {
        for layer in &layers {
            let mut desired = Vec::with_capacity(layer.len());
            for &item in layer {
                let mut sum = 0.0f32;
                let mut count = 0usize;
                if let Some(list) = neighbors.get(&item) {
                    for neighbor in list {
                        if let Some(&c) = center.get(neighbor) {
                            sum += c;
                            count += 1;
                        }
                    }
                }
                desired.push(if count > 0 {
                    sum / count as f32
                } else {
                    center.get(&item).copied().unwrap_or(0.0)
                });
            }
            let placed = place_layer_centers(layer, &desired, nodes, NODE_GAP);
            for (&item, c) in layer.iter().zip(placed) {
                center.insert(item, c);
            }
        }
    }

    // 层内最小 y 归零。
    let mut min_y = f32::INFINITY;
    for layer in &layers {
        for &item in layer {
            let h = item.height(nodes);
            let top = center.get(&item).copied().unwrap_or(0.0) - h / 2.0;
            min_y = min_y.min(top);
        }
    }
    if !min_y.is_finite() {
        min_y = 0.0;
    }

    // 横向：每层列宽取该层最宽真实卡片；层间保留通道间距。
    let mut positions = Vec::new();
    let mut cursor_x = 0.0f32;
    let mut max_x = 0.0f32;
    for layer in &layers {
        let column_w = layer
            .iter()
            .map(|item| item.width(nodes))
            .fold(0.0f32, f32::max);
        for &item in layer {
            let w = item.width(nodes);
            let h = item.height(nodes);
            let x = cursor_x + (column_w - w) / 2.0;
            let y = center.get(&item).copied().unwrap_or(0.0) - h / 2.0 - min_y;
            if let Item::Real(node_idx) = item {
                positions.push((node_idx, x, y));
                max_x = max_x.max(x + w);
            }
        }
        cursor_x += column_w + LAYER_GAP;
    }
    let height = positions
        .iter()
        .map(|&(idx, _, y)| y + nodes[idx].height)
        .fold(0.0f32, f32::max);
    ComponentLayout {
        positions,
        width: max_x,
        height,
    }
}

/// 按相邻层邻居的平均位置重排本层；无邻居的节点保持原相对位置。
fn reorder_layer(
    layer_idx: usize,
    ref_idx: usize,
    layers: &mut [Vec<Item>],
    neighbors: &HashMap<Item, Vec<Item>>,
) {
    if layers[layer_idx].is_empty() {
        return;
    }
    let ref_order: HashMap<Item, usize> = layers[ref_idx]
        .iter()
        .enumerate()
        .map(|(i, item)| (*item, i))
        .collect();
    let old_order: HashMap<Item, usize> = layers[layer_idx]
        .iter()
        .enumerate()
        .map(|(i, item)| (*item, i))
        .collect();
    let mut keyed: Vec<(f32, usize, Item)> = layers[layer_idx]
        .iter()
        .enumerate()
        .map(|(old_idx, &item)| {
            let mut sum = 0.0f32;
            let mut count = 0usize;
            if let Some(list) = neighbors.get(&item) {
                for neighbor in list {
                    if let Some(&pos) = ref_order.get(neighbor) {
                        sum += pos as f32;
                        count += 1;
                    }
                }
            }
            let key = if count > 0 {
                sum / count as f32
            } else {
                old_idx as f32
            };
            (key, old_order.get(&item).copied().unwrap_or(old_idx), item)
        })
        .collect();
    keyed.sort_by(|a, b| {
        a.0.total_cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    layers[layer_idx] = keyed.into_iter().map(|(_, _, item)| item).collect();
}

/// 给定各节点期望中心，求满足顺序与最小间距的最近中心位置（保序最小二乘 / PAVA）。
fn place_layer_centers(
    layer: &[Item],
    desired: &[f32],
    nodes: &[LayoutNode<'_>],
    gap: f32,
) -> Vec<f32> {
    if layer.is_empty() {
        return Vec::new();
    }
    // 变换 z_i = c_i - prefix_i 后约束为 z 非递减，对 e_i = desired_i - prefix_i 做 PAVA。
    let mut prefix = Vec::with_capacity(layer.len());
    let mut acc = 0.0f32;
    prefix.push(0.0);
    for i in 1..layer.len() {
        let prev = layer[i - 1].height(nodes);
        let cur = layer[i].height(nodes);
        acc += prev / 2.0 + gap + cur / 2.0;
        prefix.push(acc);
    }
    // block: (sum, count, start_idx)
    let mut blocks: Vec<(f32, usize, usize)> = Vec::with_capacity(layer.len());
    for i in 0..layer.len() {
        let e = desired[i] - prefix[i];
        blocks.push((e, 1, i));
        while blocks.len() >= 2 {
            let last = blocks[blocks.len() - 1];
            let prev = blocks[blocks.len() - 2];
            if prev.0 / prev.1 as f32 <= last.0 / last.1 as f32 {
                break;
            }
            blocks.pop();
            let merged = (prev.0 + last.0, prev.1 + last.1, prev.2);
            let idx = blocks.len();
            blocks.insert(idx, merged);
        }
    }
    let mut out = vec![0.0f32; layer.len()];
    for (sum, count, start) in blocks {
        let mean = sum / count as f32;
        for (offset, slot) in out.iter_mut().enumerate().skip(start).take(count) {
            *slot = mean + prefix[offset];
        }
    }
    out
}

/// 迭代式 Kosaraju 强连通分量：避免深链递归栈溢出；输出按最小节点下标排序，结果确定。
fn kosaraju_scc(nodes: &[usize], adj: &HashMap<usize, Vec<usize>>) -> Vec<Vec<usize>> {
    let mut sorted = nodes.to_vec();
    sorted.sort_unstable();
    let mut visited: BTreeSet<usize> = BTreeSet::new();
    let mut order: Vec<usize> = Vec::with_capacity(sorted.len());
    // 第一遍：迭代 DFS 求后序。
    for &start in &sorted {
        if visited.contains(&start) {
            continue;
        }
        let mut stack: Vec<(usize, usize)> = vec![(start, 0)];
        visited.insert(start);
        while let Some((node, next_idx)) = stack.last_mut() {
            let targets = adj.get(node).map(Vec::as_slice).unwrap_or(&[]);
            if *next_idx < targets.len() {
                let next = targets[*next_idx];
                *next_idx += 1;
                if visited.insert(next) {
                    stack.push((next, 0));
                }
            } else {
                let done = *node;
                stack.pop();
                order.push(done);
            }
        }
    }
    // 反向图。
    let mut reverse: HashMap<usize, Vec<usize>> = sorted.iter().map(|&i| (i, Vec::new())).collect();
    for (&from, targets) in adj {
        for &to in targets {
            reverse.entry(to).or_default().push(from);
        }
    }
    let mut assigned: BTreeSet<usize> = BTreeSet::new();
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &start in order.iter().rev() {
        if !assigned.insert(start) {
            continue;
        }
        let mut group = Vec::new();
        let mut stack = vec![start];
        while let Some(cur) = stack.pop() {
            group.push(cur);
            if let Some(sources) = reverse.get(&cur) {
                for &src in sources {
                    if assigned.insert(src) {
                        stack.push(src);
                    }
                }
            }
        }
        group.sort_unstable();
        groups.push(group);
    }
    groups.sort_by_key(|group| group[0]);
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nodes<'a>(names: &[&'a str]) -> Vec<LayoutNode<'a>> {
        names
            .iter()
            .map(|name| LayoutNode {
                name,
                width: ER_CARD_W,
                height: 200.0,
            })
            .collect()
    }

    fn edge<'a>(from: &'a str, to: &'a str) -> LayoutEdge<'a> {
        LayoutEdge { from, to }
    }

    fn assert_no_overlap(result: &ErLayoutResult, nodes: &[LayoutNode<'_>]) {
        let rects: Vec<(f32, f32, f32, f32)> = nodes
            .iter()
            .filter_map(|node| {
                let &(x, y, _) = result.get(node.name)?;
                Some((x, y, x + node.width, y + node.height))
            })
            .collect();
        for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let a = rects[i];
                let b = rects[j];
                let overlap = a.0 < b.2 && b.0 < a.2 && a.1 < b.3 && b.1 < a.3;
                assert!(!overlap, "cards {i} and {j} overlap: {a:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn referenced_table_is_left_of_referencing_table() {
        let n = nodes(&["orders", "customers", "order_items"]);
        let e = [edge("orders", "customers"), edge("order_items", "orders")];
        let result = er_relation_layout(&n, &e);
        let x = |name: &str| result.get(name).unwrap().0;
        assert!(x("customers") < x("orders"), "被引用方应靠左");
        assert!(x("orders") < x("order_items"), "引用方应靠右");
        assert_no_overlap(&result, &n);
        assert_eq!(result["customers"].2, result["orders"].2);
    }

    #[test]
    fn cycle_compresses_into_same_layer_without_overlap() {
        let n = nodes(&["a", "b", "c"]);
        let e = [edge("a", "b"), edge("b", "a"), edge("c", "a")];
        let result = er_relation_layout(&n, &e);
        assert_eq!(result["a"].0, result["b"].0, "环内节点同层");
        assert_ne!(result["a"].1, result["b"].1);
        assert!(result["a"].0 < result["c"].0);
        assert_no_overlap(&result, &n);
    }

    #[test]
    fn long_edge_and_crossing_graph_stays_deterministic_and_clear() {
        let n = nodes(&["root", "left", "right", "leaf", "mid"]);
        let e = [
            edge("root", "left"),
            edge("root", "right"),
            edge("left", "leaf"),
            edge("right", "leaf"),
            edge("mid", "leaf"),
        ];
        let first = er_relation_layout(&n, &e);
        let second = er_relation_layout(&n, &e);
        assert_eq!(first, second, "布局必须确定");
        assert_no_overlap(&first, &n);
        // leaf 被多个节点引用，应在最左层；root 只引用 left/right，应在最右层。
        assert!(first["leaf"].0 < first["left"].0);
        assert!(first["left"].0 < first["root"].0);
    }

    #[test]
    fn isolated_tables_use_separate_grid_and_component_marker() {
        let n = nodes(&["a", "b", "solo1", "solo2", "solo3"]);
        let e = [edge("a", "b")];
        let result = er_relation_layout(&n, &e);
        assert_eq!(result["a"].2, 0);
        assert_eq!(result["b"].2, 0);
        for name in ["solo1", "solo2", "solo3"] {
            assert_eq!(result[name].2, -1);
        }
        assert_no_overlap(&result, &n);
    }

    #[test]
    fn duplicate_edges_and_self_loops_do_not_break_layout() {
        let n = nodes(&["a", "b"]);
        let e = [
            edge("a", "b"),
            edge("a", "b"),
            edge("a", "a"),
            edge("missing", "a"),
        ];
        let result = er_relation_layout(&n, &e);
        assert_eq!(result.len(), 2);
        assert!(result["b"].0 < result["a"].0);
        assert_no_overlap(&result, &n);
    }

    #[test]
    fn empty_input_returns_empty_layout() {
        let result = er_relation_layout(&[], &[]);
        assert!(result.is_empty());
    }
}
