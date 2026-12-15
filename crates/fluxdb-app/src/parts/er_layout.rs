// ER 关系布局（Sugiyama 算法位于独立 crate `fluxdb-er-layout`）。
//
// 本文件只做两件事：
// - 把核心表模型映射为纯布局输入（真实卡片宽高、外键引用方向）；
// - 保留占用感知落位 `er_place_avoiding_overlaps` 及几何辅助类型，供 desktop 调用。

pub use fluxdb_er_layout::{ER_CARD_H_MAX, ER_CARD_W, ErLayoutResult, LayoutEdge, LayoutNode};

/// 关联组件内水平卡片间隔。
pub const ER_X_GAP: f32 = 96.0;
/// 关联组件内垂直卡片间隔（容纳最高卡片 + 40px 最小垂直间距）。
pub const ER_Y_GAP: f32 = 320.0;
/// 组件之间水平间隔（给连线留通道）。
pub const ER_COMPONENT_GAP: f32 = 96.0;
/// 层间水平间距：必须 ≥ 卡宽 + 通道，使相邻层卡片矩形不相交（层距 96 会重叠）。
pub const ER_LAYER_X: f32 = ER_CARD_W + 48.0;

/// 由表与真实外键边计算关系布局。所有表（含孤立表）都有坐标，无截断。
pub fn er_relation_layout(
    tables: &[fluxdb_core::ErTableNode],
    edges: &[fluxdb_core::ErForeignKeyEdge],
) -> ErLayoutResult {
    let nodes: Vec<LayoutNode<'_>> = tables
        .iter()
        .map(|table| LayoutNode {
            name: table.name.as_str(),
            width: ER_CARD_W,
            height: er_table_card_height(table),
        })
        .collect();
    let layout_edges: Vec<LayoutEdge<'_>> = edges
        .iter()
        .map(|edge| LayoutEdge {
            from: edge.from_table.as_str(),
            to: edge.to_table.as_str(),
        })
        .collect();
    fluxdb_er_layout::er_relation_layout(&nodes, &layout_edges)
}

/// 与桌面端 `card_height` 保持一致的卡片高度，布局据此避免纵向重叠。
fn er_table_card_height(table: &fluxdb_core::ErTableNode) -> f32 {
    const ACCENT_BAR: f32 = 4.0;
    const HEADER: f32 = 30.0;
    const PAD_Y: f32 = 6.0;
    const ROW: f32 = 22.0;
    const MAX_ROWS: usize = 8;
    const FOOTER: f32 = 20.0;
    if !matches!(table.status, fluxdb_core::ErLoadStatus::Loaded) {
        // 未加载/加载中/失败按最大包络预留，与 desktop `er_card_size` 一致，
        // 避免字段到达变高后与邻居重叠。
        return ER_CARD_H_MAX;
    }
    let ncols = table.columns.len();
    let rows = if ncols > 0 { ncols.min(MAX_ROWS) } else { 1 };
    let footer = if ncols > MAX_ROWS { FOOTER } else { 0.0 };
    ACCENT_BAR + HEADER + PAD_Y + rows as f32 * ROW + footer
}

// ---------------------------------------------------------------------------
// 占用感知落位（er-ui-relationship-canvas.md §6.2/§6.3）
//
// `er_relation_layout` 只能看到“本次参与布局的表”，对画布上已有的坐标一无所知。
// 于是新增表（例如新加 schema 的表）会照抄布局原点，直接压在用户已固定的表之上。
// 本节的纯函数把“已占矩形”当作障碍，给出不重叠的落位结果，供 desktop 调用。
// ---------------------------------------------------------------------------

/// 相邻卡片（组）之间要求保留的最小通道间距。
pub const ER_PLACE_GAP: f32 = 40.0;
/// 螺旋搜索的最大环数：每环向外扩一个卡片步长，超出后走下方追加带。
pub const ER_PLACE_MAX_RINGS: i32 = 32;

/// 世界坐标下的卡片占位矩形（含边框）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ErRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ErRect {
    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    /// 与另一矩形是否相交；边相切不算相交。
    pub fn intersects(self, other: ErRect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    /// 四周外扩 `gap`（用于保证卡片之间留有通道间距，而非刚刚相切）。
    pub fn inflate(self, gap: f32) -> ErRect {
        ErRect {
            x: self.x - gap,
            y: self.y - gap,
            w: self.w + gap * 2.0,
            h: self.h + gap * 2.0,
        }
    }
}

/// 把 `candidates` 的理想坐标调整为不与 `occupied` 已占矩形相交的落位结果。
///
/// 规则：
/// - 同一连通分量（`ErLayoutResult` 的分量序号）整体刚性平移：组内相对位置与连线走向不变；
///   分量之间没有边，因此刚性平移不会破坏任何关系。孤立表（分量 -1）各自独立落位，
///   避免互不相干的表被捆成一个刚体。
/// - 组从候选位置起由近及远螺旋搜索首个合法位置：最近优先 ≈「安排在邻居附近的空闲处」。
/// - 优先选择不会把卡片推到负世界坐标的方向；确有需要时才允许负坐标。
/// - 搜索有界（`max_rings`）；耗尽后退到所有占用矩形下方的追加带并告警，绝不静默重叠。
/// - `occupied` 全程只读：已固定表的坐标永不被本函数修改（新增表让位于既有节点）。
pub fn er_place_avoiding_overlaps(
    candidates: &ErLayoutResult,
    sizes: &std::collections::BTreeMap<String, (f32, f32)>,
    occupied: &[ErRect],
    gap: f32,
    max_rings: i32,
) -> ErLayoutResult {
    let size_of = |name: &str| sizes.get(name).copied().unwrap_or((ER_CARD_W, ER_CARD_H_MAX));
    let rect_at = |name: &str, x: f32, y: f32| {
        let (w, h) = size_of(name);
        ErRect { x, y, w, h }
    };

    // 分组：分量号 >= 0 按分量成组；孤立表（-1）按表名各自成组。
    type GroupMap = std::collections::BTreeMap<String, Vec<(String, (f32, f32, i32))>>;
    let mut groups = GroupMap::new();
    for (name, &(x, y, comp)) in candidates {
        let key = if comp >= 0 {
            format!("c{comp}")
        } else {
            format!("i{name}")
        };
        groups.entry(key).or_default().push((name.clone(), (x, y, comp)));
    }

    let mut blockers: Vec<ErRect> = occupied.to_vec();
    let mut out = ErLayoutResult::new();
    let mut keys: Vec<String> = groups.keys().cloned().collect();
    keys.sort();

    for key in keys {
        let mut group = groups.remove(&key).unwrap_or_default();
        group.sort_by(|a, b| a.0.cmp(&b.0));

        // 组内刚性平移：搜索步长取组内最大卡片尺寸 + 通道（按实际尺寸，不用最大包络，
        // 否则新增表会被无谓地推远；调用方对未加载表已给出包络尺寸兜底）。
        let mut step_x = 0.0f32;
        let mut step_y = 0.0f32;
        for (name, _) in &group {
            let (w, h) = size_of(name);
            step_x = step_x.max(w + gap);
            step_y = step_y.max(h + gap);
        }
        if step_x <= 0.0 || step_y <= 0.0 {
            step_x = ER_CARD_W + gap;
            step_y = ER_CARD_H_MAX + gap;
        }

        // 偏移量是否让组内所有卡片保持非负世界坐标（优先方向，避免把新增表推到左上无限远处）。
        let non_negative = |offset: (f32, f32)| {
            group
                .iter()
                .all(|(_, (x, y, _))| x + offset.0 >= 0.0 && y + offset.1 >= 0.0)
        };
        // 组整体平移后是否与所有已占矩形保持 `gap` 通道间距。
        let clear = |offset: (f32, f32)| {
            group.iter().all(|(name, (x, y, _))| {
                let probe = rect_at(name, x + offset.0, y + offset.1).inflate(gap);
                blockers.iter().all(|b| !probe.intersects(*b))
            })
        };
        // 环内候选偏移：确定性排序（同环内按距离、再按坐标），最近优先。
        let ring_offsets = |ring: i32| {
            let mut offsets: Vec<(i32, i32)> = Vec::new();
            for dx in -ring..=ring {
                for dy in -ring..=ring {
                    if dx.abs().max(dy.abs()) == ring {
                        offsets.push((dx, dy));
                    }
                }
            }
            offsets.sort_by_key(|(dx, dy)| (dx * dx + dy * dy, *dx, *dy));
            offsets
        };

        let search = |require_non_negative: bool| -> Option<(f32, f32)> {
            for ring in 0..=max_rings.max(0) {
                for (dx, dy) in ring_offsets(ring) {
                    let offset = (dx as f32 * step_x, dy as f32 * step_y);
                    if require_non_negative && !non_negative(offset) {
                        continue;
                    }
                    if clear(offset) {
                        return Some(offset);
                    }
                }
            }
            None
        };

        // 两趟：先只找不越界的解，找不到才允许负坐标，仍找不到才退到下方追加带。
        let offset = search(true).or_else(|| search(false)).unwrap_or_else(|| {
            let bottom = blockers
                .iter()
                .map(|b| b.bottom())
                .fold(f32::NEG_INFINITY, f32::max);
            let min_y = group
                .iter()
                .map(|(_, (_, y, _))| *y)
                .fold(f32::INFINITY, f32::min);
            let target = if bottom.is_finite() { bottom + gap } else { 0.0 };
            tracing::warn!(
                group = %key,
                tables = group.len(),
                "ER 避让搜索超限，整体退到已占区域下方追加带"
            );
            (0.0, target - min_y)
        });

        let mut placed_rects: Vec<ErRect> = Vec::with_capacity(group.len());
        for (name, (x, y, comp)) in group {
            let (nx, ny) = (x + offset.0, y + offset.1);
            placed_rects.push(rect_at(&name, nx, ny));
            out.insert(name, (nx, ny, comp));
        }
        // 已落位组本身成为后续组的障碍（保证组间也不重叠）。
        blockers.extend(placed_rects);
    }
    out
}

