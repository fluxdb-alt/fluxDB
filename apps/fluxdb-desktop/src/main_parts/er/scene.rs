// ER 画布场景几何与查询（er-ui-relationship-canvas.md）。
//
// 几何全部使用世界坐标（卡片宽高固定，屏幕尺寸 = 世界尺寸 × zoom）：
// - 节点位置、字段滚动、卡片尺寸都在世界坐标；缩放只改变视口变换与 LOD，不改几何。
// - 字段级端口：连线端点接具体字段行中心；字段随滚动移动；字段离屏时用上下汇总端口。
// - 路由缓存按节点坐标/滚动增量失效：平移、缩放、选中不重路由；拖动只重路由受影响边。
// - 布局由 app 层 `er_relation_layout`（独立 crate `fluxdb-er-layout`）提供。

/// 卡片宽度（世界坐标）。集中定义，不按表名变化。
const NODE_WIDTH: f32 = 252.0;
/// 顶部色带高。
const ACCENT_BAR: f32 = 4.0;
/// 表头高。
const NODE_HEADER: f32 = 30.0;
/// 字段区上下内边距合计。
const FIELD_PAD_Y: f32 = 6.0;
/// 单行字段高。
const NODE_FIELD_ROW: f32 = 22.0;
/// 卡片内字段可视最大行数。
const MAX_FIELD_ROWS: usize = 8;
/// 长表页脚高。
const LONG_FOOTER: f32 = 20.0;
/// 连线从端口水平出走距离。
const PORT_OFFSET: f32 = 14.0;
/// 节点逻辑网格（可见查询，格子数有界）。
const NODE_GRID_CELL: f32 = 420.0;
/// 适配范围（fit）四周留白（世界/屏幕逻辑像素）。
const FIT_MARGIN: f32 = 32.0;
/// 可见区域四周的 overscan（世界坐标）。
const OVERSCAN: f32 = 200.0;
/// 孤立表分量序号（外围区）。
const ISOLATE_COMPONENT: i32 = -1;

/// 缩放安全范围（视图变换缩放）。
const ER_MIN_SCALE: f32 = 0.15;
const ER_MAX_SCALE: f32 = 4.0;
/// 细节档位：≥ FULL 渲染完整字段/类型/图标；≥ COMPACT 保留表头与字段名；
/// 低于 COMPACT 仅保留卡片轮廓与表头（字段/端口隐藏，几何仍按世界尺寸）。
const ER_LOD_FULL_SCALE: f32 = 0.85;
const ER_LOD_COMPACT_SCALE: f32 = 0.6;
/// 缩放细节档位。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErLod {
    Full,
    Compact,
    Minimal,
}

impl ErLod {
    fn from_scale(scale: f32) -> Self {
        if scale >= ER_LOD_FULL_SCALE {
            Self::Full
        } else if scale >= ER_LOD_COMPACT_SCALE {
            Self::Compact
        } else {
            Self::Minimal
        }
    }

    fn shows_fields(self) -> bool {
        !matches!(self, Self::Minimal)
    }
}

/// 端点基数标记（crow's foot）：仅来自逻辑关系 `match_cardinality`。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum ErCardinalityMark {
    /// 未知或物理外键：不猜语义，仅画普通端点/方向箭头。
    #[default]
    None,
    /// 恰好一个（单竖线）。
    One,
    /// 零或一个（圆圈 + 竖线）。
    ZeroOrOne,
    /// 多个（三叉 crow's foot）。
    Many,
}

/// 一条逻辑关系两端可绘制的基数：`from_mark` 画在左/引用端（right_to_left），
/// `to_mark` 画在右/被引用端（left_to_right）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct ErLogicalCardinality {
    from_mark: ErCardinalityMark,
    to_mark: ErCardinalityMark,
}

/// 由核心基数构造端点标记；未知或区间不支持时返回 None，不猜测。
fn er_cardinality_mark(card: &fluxdb_core::ErCardinality) -> ErCardinalityMark {
    use fluxdb_core::ErCardinalityBound::{Many, One, Unknown, Zero};
    match (card.min, card.max) {
        (_, Unknown) => ErCardinalityMark::None,
        (_, Many) => ErCardinalityMark::Many,
        (One, One) => ErCardinalityMark::One,
        (Zero, One) => ErCardinalityMark::ZeroOrOne,
        _ => ErCardinalityMark::None,
    }
}

/// 从逻辑关系列表提取 id → 两端标记。只供 `logic:{id}:{idx}` 边使用。
fn er_logical_cardinality_map(
    relationships: &[fluxdb_core::ErRelationship],
) -> BTreeMap<String, ErLogicalCardinality> {
    relationships
        .iter()
        .map(|rel| {
            (
                rel.id.clone(),
                ErLogicalCardinality {
                    // left=引用方（from），right=被引用方（to）；
                    // right_to_left 描述每个 right 对应多少 left，标记画在 left 端。
                    from_mark: er_cardinality_mark(&rel.match_cardinality.right_to_left),
                    to_mark: er_cardinality_mark(&rel.match_cardinality.left_to_right),
                },
            )
        })
        .collect()
}

/// 一列字段行的展示数据（名称/图标状态/类型来源分开）。
#[derive(Clone, Debug, PartialEq)]
struct NodeColumnDisplay {
    name: String,
    type_name: Option<String>,
    primary: bool,
    /// 该列是否出现在已加载关系（外键）的某一端。只依据真实边数据回填。
    foreign_key: bool,
}

/// 表节点元数据（不可变拓扑 + 展示列）。坐标为可变状态，不在场景里。
struct ErNodeMeta {
    name: String,
    /// 节点视图复用的共享表名，避免每帧克隆字符串。
    name_rc: Rc<str>,
    idx: usize,
    /// 连通分量序号：UI 据此从统一主题调色板稳定取色；-1 为孤立表（外围）。
    color_idx: i32,
    status: ErLoadStatus,
    /// 表注释（搜索命中注释、tooltip 展示完整说明用）。
    comment: Option<String>,
    columns: Vec<NodeColumnDisplay>,
    /// 该表是否参与至少一条已加载关系（决定是否显示「分配色」）。
    has_edge: bool,
    /// 该表作为关系端点出现的字段列下标集合（用于隐藏字段汇总端口计数）。
    edge_columns: std::collections::BTreeSet<usize>,
    /// 字段下标 → 关联目标展示串（`表.字段`），供隐藏字段汇总端口的定位菜单逐项列出
    /// （§4.2：多字段列出字段及关联目标，单字段可直接定位）。
    field_targets: std::collections::BTreeMap<usize, Vec<String>>,
}

/// 由边名提取本地逻辑关系 id：`logic:{id}:{idx}` → 取 `logic:` 后、下一个 `:` 前的段。
/// 物理外键边名不以 `logic:` 开头 → None。
fn er_logical_rel_id(edge_name: &str) -> Option<String> {
    edge_name
        .strip_prefix("logic:")
        .and_then(|rest| rest.split(':').next())
        .map(str::to_string)
}

/// 连线拓扑：端点表 + 字段列（全局列序；字段未加载/不存在时为 None → 汇总/待加载端口）。
/// 端点所在表可自关联（from_idx==to_idx）。
#[derive(Clone, Debug)]
struct ErEdgeTopo {
    from_idx: usize,
    to_idx: usize,
    from_column: Option<usize>,
    to_column: Option<usize>,
    /// 本地逻辑关系 id（边名 `logic:{id}:{idx}` 提取）；物理外键为 None。
    /// 供「点击逻辑边展开抽屉选中该关系」定位（§五.7）。
    logical_rel_id: Option<Rc<str>>,
    /// 该边是否为本地逻辑关系（决定虚线与 crow's foot 是否可用）。
    is_logical: bool,
    /// 两端基数标记；物理外键/未知基数为 None。
    from_card: ErCardinalityMark,
    to_card: ErCardinalityMark,
    /// 同表对并行边的稳定通道序号（构图时一次分配，增量路由不漂移）。
    channel_seq: usize,
    /// 关系说明：`表.字段 → 表.字段`（构图时一次生成）。
    desc: Rc<str>,
}

/// 画布场景：不可变拓扑与展示列（Send，可后台构建）。
struct ErScene {
    nodes: Vec<ErNodeMeta>,
    edges: Vec<ErEdgeTopo>,
    /// 折线路由缓存（RefCell：materialize 以 &self 每帧调用，场景本身不可变）。
    route_cache: std::cell::RefCell<Option<ErRouteCache>>,
}

/// 路由缓存：保存上一帧世界几何与全部边路由结果。
/// 平移/缩放/选中不进入缓存键；坐标或字段滚动变化时只重算受影响边。
struct ErRouteCache {
    positions: Vec<(f32, f32)>,
    scrolls: Vec<f32>,
    /// 是否处于 Minimal LOD（仅影响端口锚点：字段端口退到卡片底边）。
    minimal: bool,
    grid: Rc<ErNodeGrid>,
    routed: Rc<Vec<ErEdgeView>>,
}

/// 单帧物化的节点视图（世界坐标几何 + 状态）。
#[derive(Clone)]
struct ErNodeView {
    idx: usize,
    name: Rc<str>,
    /// 世界坐标（左上角）。
    x: f32,
    y: f32,
    /// 世界尺寸（固定，不随缩放变化）。
    width: f32,
    height: f32,
    /// 字段滚动偏移（世界坐标 px，随卡片一起缩放）。
    scroll_px: f32,
    selected: bool,
}

/// 单帧物化的折线视图（world 坐标折线段 + 两端锚点 + 关系说明）。
#[derive(Clone, Debug)]
struct ErEdgeView {
    /// 场景内边序号（稳定，供 hover 命中比对）。
    idx: usize,
    points: Rc<[(f32, f32)]>,
    from_idx: usize,
    to_idx: usize,
    from_anchor: ErAnchor,
    to_anchor: ErAnchor,
    /// 本地逻辑关系 id（供点击展开抽屉定位；物理外键为 None）。
    logical_rel_id: Option<Rc<str>>,
    /// 是否为本地逻辑关系（虚线 + 基数端点）。
    is_logical: bool,
    from_card: ErCardinalityMark,
    to_card: ErCardinalityMark,
    /// 关系说明：`表.字段 → 表.字段`（约束名）。选中/hover 展示（§5.2）。
    desc: Rc<str>,
}

/// 环境：每帧物化时需要的可变状态（坐标/滚动/选中/固定），由桌面状态读入。
struct ErEnv {
    /// 每个节点下标 → (x, y)（自由世界坐标）。
    positions: Vec<(f32, f32)>,
    /// 每个节点下标 → 字段滚动 px（世界坐标）。
    scrolls: Vec<f32>,
    /// 选中表下标。
    selected: Option<usize>,
}

/// 卡片外框高度（世界坐标）。几何与绘制共用同一来源。
fn card_height(status: ErLoadStatus, ncols: usize) -> f32 {
    let content_rows = match status {
        ErLoadStatus::Loaded if ncols > 0 => ncols.min(MAX_FIELD_ROWS),
        ErLoadStatus::Loaded => 1,
        ErLoadStatus::NotLoaded | ErLoadStatus::Loading => 3,
        ErLoadStatus::Failed => 1,
    };
    let footer = if matches!(status, ErLoadStatus::Loaded) && ncols > MAX_FIELD_ROWS {
        LONG_FOOTER
    } else {
        0.0
    };
    ACCENT_BAR + NODE_HEADER + FIELD_PAD_Y + content_rows as f32 * NODE_FIELD_ROW + footer
}

/// 由纯数据图构图（拓扑 + 展示列 + 分量色）。
/// `layout` 为 app 层 `er_relation_layout` 的结果（表名 → (x,y,分量)）。
/// `cardinalities` 为逻辑关系 id → 两端基数标记（来自 `match_cardinality`）。
fn build_er_scene(
    graph: &ErGraphData,
    layout: &ErLayoutResult,
    cardinalities: &BTreeMap<String, ErLogicalCardinality>,
) -> ErScene {
    let mut name_to_layout: std::collections::HashMap<&str, (f32, f32, i32)> =
        std::collections::HashMap::new();
    for (name, &(x, y, c)) in layout {
        name_to_layout.insert(name.as_str(), (x, y, c));
    }
    // 表名 → 节点下标。
    let mut nodes = Vec::with_capacity(graph.tables.len());
    let mut name_to_idx: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
    for (idx, table) in graph.tables.iter().enumerate() {
        name_to_idx.insert(table.name.as_str(), idx);
        let color = name_to_layout
            .get(table.name.as_str())
            .map(|t| t.2)
            .unwrap_or(ISOLATE_COMPONENT);
        let cols = table
            .columns
            .iter()
            .map(|c| NodeColumnDisplay {
                name: c.name.clone(),
                type_name: c.type_name.clone(),
                primary: c.primary_key,
                foreign_key: false,
            })
            .collect();
        nodes.push(ErNodeMeta {
            name: table.name.clone(),
            name_rc: Rc::from(table.name.as_str()),
            idx,
            color_idx: color,
            status: table.status,
            comment: table.comment.clone(),
            columns: cols,
            has_edge: false,
            edge_columns: std::collections::BTreeSet::new(),
            field_targets: std::collections::BTreeMap::new(),
        });
    }
    // 回填外键列标记 + has_edge。
    // 只把真正持有外键的 from 端列标为 FK（引用端字段自身持有外键约束）。
    for e in &graph.edges {
        if let Some(&fi) = name_to_idx.get(e.from_table.as_str()) {
            if let Some(c) = nodes[fi]
                .columns
                .iter_mut()
                .find(|c| c.name == e.from_column)
            {
                c.foreign_key = true;
            }
            nodes[fi].has_edge = true;
        }
        if let Some(&ti) = name_to_idx.get(e.to_table.as_str()) {
            nodes[ti].has_edge = true;
        }
    }
    // 边拓扑（字段列序 -> 全局下标）+ 每表端点字段集合（供汇总端口计数 + 定位菜单）。
    let mut edges = Vec::new();
    let mut edge_cols: Vec<std::collections::BTreeSet<usize>> =
        vec![std::collections::BTreeSet::new(); nodes.len()];
    let mut field_targets: Vec<std::collections::BTreeMap<usize, Vec<String>>> =
        vec![std::collections::BTreeMap::new(); nodes.len()];
    let mut pair_seq: std::collections::HashMap<(usize, usize), usize> =
        std::collections::HashMap::new();
    for e in &graph.edges {
        let Some(&fi) = name_to_idx.get(e.from_table.as_str()) else {
            continue;
        };
        let Some(&ti) = name_to_idx.get(e.to_table.as_str()) else {
            continue;
        };
        let from_col = nodes[fi]
            .columns
            .iter()
            .position(|c| c.name == e.from_column);
        let to_col = nodes[ti]
            .columns
            .iter()
            .position(|c| c.name == e.to_column);
        if let Some(c) = from_col {
            edge_cols[fi].insert(c);
            field_targets[fi]
                .entry(c)
                .or_default()
                .push(format!("{}.{}", nodes[ti].name, e.to_column));
        }
        if let Some(c) = to_col {
            edge_cols[ti].insert(c);
            field_targets[ti]
                .entry(c)
                .or_default()
                .push(format!("{}.{}", nodes[fi].name, e.from_column));
        }
        let logical_id = er_logical_rel_id(&e.name);
        let (from_card, to_card) = logical_id
            .as_deref()
            .and_then(|id| cardinalities.get(id))
            .map(|c| (c.from_mark, c.to_mark))
            .unwrap_or_default();
        let pair_key = (fi.min(ti), fi.max(ti));
        let seq = {
            let n = pair_seq.entry(pair_key).or_insert(0);
            let s = *n;
            *n += 1;
            s
        };
        let desc: Rc<str> = Rc::from(format!(
            "{}.{} → {}.{}",
            nodes[fi].name, e.from_column, nodes[ti].name, e.to_column
        ));
        edges.push(ErEdgeTopo {
            from_idx: fi,
            to_idx: ti,
            from_column: from_col,
            to_column: to_col,
            logical_rel_id: logical_id.as_deref().map(Rc::from),
            is_logical: logical_id.is_some(),
            from_card,
            to_card,
            channel_seq: seq,
            desc,
        });
    }
    for i in 0..nodes.len() {
        nodes[i].edge_columns = std::mem::take(&mut edge_cols[i]);
        nodes[i].field_targets = std::mem::take(&mut field_targets[i]);
    }
    ErScene {
        nodes,
        edges,
        route_cache: std::cell::RefCell::new(None),
    }
}

/// 由环境物化每帧场景视图（节点矩形 + 网格 + 可见查询 + 折线）。
impl ErScene {
    /// 生成节点视图（世界坐标几何 + 状态），供渲染与网格重建。
    /// 真缩放：世界宽高固定，低缩放由 LOD 在渲染层隐藏细节。
    fn node_views(&self, env: &ErEnv) -> Vec<ErNodeView> {
        self.nodes
            .iter()
            .map(|m| {
                let (x, y) = env.positions[m.idx];
                ErNodeView {
                    idx: m.idx,
                    name: m.name_rc.clone(),
                    x,
                    y,
                    width: NODE_WIDTH,
                    height: card_height(m.status, m.columns.len()),
                    scroll_px: env.scrolls.get(m.idx).copied().unwrap_or(0.0),
                    selected: env.selected == Some(m.idx),
                }
            })
            .collect()
    }

    /// 节点网格按位置重建（O(n)）。拖动期间位置变化才重建；平移/缩放复用。
    fn grid_for(&self, node_views: &[ErNodeView]) -> Rc<ErNodeGrid> {
        Rc::new(ErNodeGrid::build(node_views, NODE_GRID_CELL, NODE_GRID_CELL))
    }
}

/// 视口。
#[derive(Clone, Copy, Debug)]
struct ErViewport {
    pan_x: f32,
    pan_y: f32,
    /// 视图缩放：screen = pan + world * scale。
    scale: f32,
}

impl Default for ErViewport {
    fn default() -> Self {
        Self {
            pan_x: 0.0,
            pan_y: 0.0,
            scale: 1.0,
        }
    }
}

/// 把世界包围盒整体适配进 `(cw, ch)` 画布：留 32px 四周边距、居中、缩放置于
/// `[scale_floor, 1.0]`（不放大超过 100%，小图保持原尺寸）。
fn fit_viewport_to_bbox_with_floor(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    cw: f32,
    ch: f32,
    scale_floor: f32,
) -> ErViewport {
    let world_w = (max_x - min_x).max(1.0);
    let world_h = (max_y - min_y).max(1.0);
    let margin = FIT_MARGIN * 2.0;
    // 画布过小（尚未布局完）时退化到 1.0，避免出现 0/负可用空间导致缩放异常。
    let avail_w = (cw - margin).max(1.0);
    let avail_h = (ch - margin).max(1.0);
    let scale = (avail_w / world_w)
        .min(avail_h / world_h)
        .min(1.0)
        .max(scale_floor);
    ErViewport {
        scale,
        pan_x: (cw - world_w * scale) / 2.0 - min_x * scale,
        pan_y: (ch - world_h * scale) / 2.0 - min_y * scale,
    }
}

/// 显式「适配当前范围」（工具栏）语义：允许缩到 `ER_MIN_SCALE`，把整图尽量放进一屏。
fn fit_viewport_to_bbox(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    cw: f32,
    ch: f32,
) -> ErViewport {
    fit_viewport_to_bbox_with_floor(min_x, min_y, max_x, max_y, cw, ch, ER_MIN_SCALE)
}

impl ErViewport {
    /// 安全缩放（避免除零/越界）。
    fn safe_scale(&self) -> f32 {
        self.scale.clamp(ER_MIN_SCALE, ER_MAX_SCALE)
    }

    /// 屏幕坐标 → 世界坐标（需调用方先减画布原点）。
    fn to_world_x(&self, sx: f32) -> f32 {
        (sx - self.pan_x) / self.safe_scale()
    }

    fn to_world_y(&self, sy: f32) -> f32 {
        (sy - self.pan_y) / self.safe_scale()
    }

    /// 世界坐标下当前可视范围（含 overscan）。
    fn visible_world_bounds(&self, canvas_w: f32, canvas_h: f32) -> (f32, f32, f32, f32) {
        let sc = self.safe_scale();
        (
            -self.pan_x / sc - OVERSCAN,
            -self.pan_y / sc - OVERSCAN,
            (-self.pan_x + canvas_w) / sc + OVERSCAN,
            (-self.pan_y + canvas_h) / sc + OVERSCAN,
        )
    }

    /// 以屏幕 `anchor` 为锚点缩放 `factor`：锚点下的世界点保持静止。
    fn zoom_around(&mut self, anchor_screen: (f32, f32), factor: f32) {
        let old = self.safe_scale();
        let new = (old * factor).clamp(ER_MIN_SCALE, ER_MAX_SCALE);
        if (new - old).abs() < f32::EPSILON {
            return;
        }
        let wx = self.to_world_x(anchor_screen.0);
        let wy = self.to_world_y(anchor_screen.1);
        self.scale = new;
        self.pan_x = anchor_screen.0 - wx * new;
        self.pan_y = anchor_screen.1 - wy * new;
    }
}

/// 统一网格空间索引（自由世界坐标，支持负坐标）。
/// 每格存与该格相交的节点下标；查询时取视口覆盖的格，再做精确矩形相交。
struct ErNodeGrid {
    cell_w: f32,
    cell_h: f32,
    /// 每格 -> 候选节点下标（去重）。
    cells: std::collections::HashMap<(i64, i64), Vec<usize>>,
}

impl ErNodeGrid {
    fn build(node_views: &[ErNodeView], cell_w: f32, cell_h: f32) -> Self {
        let mut cells: std::collections::HashMap<(i64, i64), Vec<usize>> =
            std::collections::HashMap::new();
        for v in node_views {
            let x0 = (v.x / cell_w).floor() as i64;
            let x1 = ((v.x + v.width) / cell_w).floor() as i64;
            let y0 = (v.y / cell_h).floor() as i64;
            let y1 = ((v.y + v.height) / cell_h).floor() as i64;
            for cx in x0..=x1 {
                for cy in y0..=y1 {
                    cells.entry((cx, cy)).or_default().push(v.idx);
                }
            }
        }
        ErNodeGrid {
            cell_w,
            cell_h,
            cells,
        }
    }

    fn query(&self, wx0: f32, wy0: f32, wx1: f32, wy1: f32) -> Vec<usize> {
        let cx0 = (wx0 / self.cell_w).floor() as i64;
        let cx1 = (wx1 / self.cell_w).floor() as i64;
        let cy0 = (wy0 / self.cell_h).floor() as i64;
        let cy1 = (wy1 / self.cell_h).floor() as i64;
        let mut out = std::collections::BTreeSet::new();
        for cx in cx0..=cx1 {
            for cy in cy0..=cy1 {
                if let Some(bucket) = self.cells.get(&(cx, cy)) {
                    out.extend(bucket.iter().copied());
                }
            }
        }
        out.into_iter().collect()
    }
}

/// 字段区视口顶部在卡片内的偏移（色带 + 表头）。
fn field_viewport_offset() -> f32 {
    ACCENT_BAR + NODE_HEADER
}

/// 字段端口锚点类型。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErAnchorKind {
    /// 字段行可见：接到真实字段行中心。
    Field,
    /// 字段被滚出可视区上沿：上汇总端口（count 为隐藏且有关联的不同字段数）。
    SummaryTop,
    /// 滚出下沿：下汇总端口。
    SummaryBottom,
    /// 字段尚未加载：表头上「字段待加载」汇总端口（临时状态，不能伪装成精确匹配）。
    Pending,
    /// 关系引用的字段不存在（加载后找不到）：表头上端口 + tooltip 说明未解析。
    Missing,
}

/// 字段端口锚点（世界坐标 + 类型）。
#[derive(Clone, Copy, Debug)]
struct ErAnchor {
    x: f32,
    y: f32,
    kind: ErAnchorKind,
}

/// 字段端口侧别：左缘 / 右缘。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ErPortSide {
    Left,
    Right,
}

/// 由世界坐标反查所在字段行（整行命中）。
/// Minimal LOD（字段隐藏）或未加载/空字段返回 None。
fn field_row_at(
    node_views: &[ErNodeView],
    scene_nodes: &[ErNodeMeta],
    wx: f32,
    wy: f32,
    scale: f32,
) -> Option<(String, String)> {
    if !ErLod::from_scale(scale).shows_fields() {
        return None;
    }
    for v in node_views.iter() {
        let meta = &scene_nodes[v.idx];
        if meta.status != ErLoadStatus::Loaded || meta.columns.is_empty() {
            continue;
        }
        let (card_l, card_r) = (v.x, v.x + v.width);
        if wx < card_l || wx > card_r {
            continue;
        }
        let (top, bottom) = (v.y, v.y + v.height);
        if wy < top || wy > bottom {
            continue;
        }
        let field_top = top + field_viewport_offset();
        let n = meta.columns.len();
        let scroll_px = v.scroll_px.clamp(
            0.0,
            ((n.saturating_sub(MAX_FIELD_ROWS)) as f32 * NODE_FIELD_ROW).max(0.0),
        );
        let rel = wy - field_top - FIELD_PAD_Y / 2.0 + scroll_px;
        let idx = (rel / NODE_FIELD_ROW).floor();
        if !(0.0..n as f32).contains(&idx) {
            continue;
        }
        let ci = idx as usize;
        let (row0, row1) = visible_row_range(n, scroll_px);
        if ci < row0 || ci > row1 {
            continue;
        }
        let row_center = ci as f32 * NODE_FIELD_ROW - scroll_px + NODE_FIELD_ROW / 2.0;
        if (rel - row_center).abs() > NODE_FIELD_ROW / 2.0 {
            continue;
        }
        return Some((meta.name.clone(), meta.columns[ci].name.clone()));
    }
    None
}

/// 由世界坐标反查所在表卡片（用于拖到表头/非字段区时仍能确定目标表）。
fn node_at(node_views: &[ErNodeView], wx: f32, wy: f32) -> Option<String> {
    node_views
        .iter()
        .find(|v| wx >= v.x && wx <= v.x + v.width && wy >= v.y && wy <= v.y + v.height)
        .map(|v| v.name.to_string())
}

/// 最近端口侧别：光标靠卡片左缘取左、靠右缘取右。
fn nearest_port_side(node_views: &[ErNodeView], table: &str, wx: f32) -> ErPortSide {
    match node_views.iter().find(|v| &*v.name == table) {
        Some(v) => {
            let mid = v.x + v.width / 2.0;
            if wx <= mid {
                ErPortSide::Left
            } else {
                ErPortSide::Right
            }
        }
        None => ErPortSide::Right,
    }
}

/// 解析指定表/字段/侧别的端口世界坐标（手动连线临时线端点）。
/// 仅当该字段行当前可见（未被滚动隐藏）且表已加载时返回；否则 None。
fn resolve_field_port(
    node_views: &[ErNodeView],
    scene_nodes: &[ErNodeMeta],
    table: &str,
    column: &str,
    side: ErPortSide,
    scale: f32,
) -> Option<(f32, f32)> {
    if !ErLod::from_scale(scale).shows_fields() {
        return None;
    }
    let v = node_views.iter().find(|v| &*v.name == table)?;
    let meta = &scene_nodes[v.idx];
    if meta.status != ErLoadStatus::Loaded {
        return None;
    }
    let ci = meta.columns.iter().position(|c| c.name == column)?;
    let n = meta.columns.len();
    let scroll_px = v.scroll_px.clamp(
        0.0,
        ((n.saturating_sub(MAX_FIELD_ROWS)) as f32 * NODE_FIELD_ROW).max(0.0),
    );
    let (row0, row1) = visible_row_range(n, scroll_px);
    if ci < row0 || ci > row1 {
        return None;
    }
    let x = match side {
        ErPortSide::Left => v.x,
        ErPortSide::Right => v.x + v.width,
    };
    let y = v.y + field_viewport_offset()
        + FIELD_PAD_Y / 2.0
        + (ci as f32 * NODE_FIELD_ROW - scroll_px)
        + NODE_FIELD_ROW / 2.0;
    Some((x, y))
}

/// 当前滚动下，字段区可见行号区间 [first, last]（含端点，闭区间）。
fn visible_row_range(ncols: usize, scroll_px: f32) -> (usize, usize) {
    let visible_rows = ncols.min(MAX_FIELD_ROWS);
    let row0 = (scroll_px / NODE_FIELD_ROW).floor().max(0.0) as usize;
    let last = (row0 + visible_rows.saturating_sub(1)).min(ncols.saturating_sub(1));
    (row0.min(ncols.saturating_sub(1)), last)
}

/// 隐藏（滚出可视区）且有关联的不同字段数：top 为可视区之上、bottom 之下。
fn summary_counts(meta: &ErNodeMeta, scroll_px: f32) -> (usize, usize) {
    if meta.status != ErLoadStatus::Loaded || meta.columns.is_empty() {
        return (0, 0);
    }
    let (row0, row1) = visible_row_range(meta.columns.len(), scroll_px);
    let top = meta.edge_columns.iter().filter(|&&c| c < row0).count();
    let bottom = meta.edge_columns.iter().filter(|&&c| c > row1).count();
    (top, bottom)
}

/// 解析一条边端点的字段锚点（世界坐标）。
/// `side_right` 决定端口接卡片左/右边界。
fn resolve_anchor(
    meta: &ErNodeMeta,
    v: &ErNodeView,
    column: Option<usize>,
    side_right: bool,
    lod: ErLod,
) -> ErAnchor {
    let px = if side_right { v.x + v.width } else { v.x };
    // Minimal LOD（字段隐藏）：不接字段行，端口退到卡片底边（汇总标记）。
    if !lod.shows_fields() {
        return ErAnchor {
            x: px,
            y: v.y + v.height,
            kind: ErAnchorKind::SummaryBottom,
        };
    }
    // 字段未加载/失败/空：表头上「字段待加载」汇总端口（临时状态）。
    if meta.status != ErLoadStatus::Loaded {
        return ErAnchor {
            x: px,
            y: v.y + field_viewport_offset() / 2.0,
            kind: ErAnchorKind::Pending,
        };
    }
    let Some(ci) = column else {
        return ErAnchor {
            x: px,
            y: v.y + field_viewport_offset() / 2.0,
            kind: ErAnchorKind::Missing,
        };
    };
    let n = meta.columns.len();
    if n == 0 {
        return ErAnchor {
            x: px,
            y: v.y + field_viewport_offset() / 2.0,
            kind: ErAnchorKind::Missing,
        };
    }
    let scroll_px = v.scroll_px.clamp(
        0.0,
        ((n.saturating_sub(MAX_FIELD_ROWS)) as f32 * NODE_FIELD_ROW).max(0.0),
    );
    let (row0, row1) = visible_row_range(n, scroll_px);
    let field_top = v.y + field_viewport_offset();
    if ci < row0 {
        ErAnchor {
            x: px,
            y: field_top,
            kind: ErAnchorKind::SummaryTop,
        }
    } else if ci > row1 {
        let visible_rows = n.min(MAX_FIELD_ROWS);
        ErAnchor {
            x: px,
            y: field_top + visible_rows as f32 * NODE_FIELD_ROW,
            kind: ErAnchorKind::SummaryBottom,
        }
    } else {
        let y = field_top
            + FIELD_PAD_Y / 2.0
            + (ci as f32 * NODE_FIELD_ROW - scroll_px)
            + NODE_FIELD_ROW / 2.0;
        ErAnchor {
            x: px,
            y,
            kind: ErAnchorKind::Field,
        }
    }
}

/// 线段与矩形相交（含边界接触），用于障碍规避与保守命中。
fn segment_intersects_rect(
    ax: f32,
    ay: f32,
    bx: f32,
    by: f32,
    rx0: f32,
    ry0: f32,
    rx1: f32,
    ry1: f32,
) -> bool {
    let p = [-bx + ax, bx - ax, -by + ay, by - ay];
    let q = [ax - rx0, rx1 - ax, ay - ry0, ry1 - ay];
    let (mut t0, mut t1) = (0.0f32, 1.0f32);
    for i in 0..4 {
        if p[i] == 0.0 {
            if q[i] < 0.0 {
                return false;
            }
        } else {
            let t = q[i] / p[i];
            if p[i] < 0.0 {
                if t > t1 {
                    return false;
                }
                if t > t0 {
                    t0 = t;
                }
            } else {
                if t < t0 {
                    return false;
                }
                if t < t1 {
                    t1 = t;
                }
            }
        }
    }
    t0 <= t1
}

/// 正交折线路由：字段端口 → 水平出走 PORT_OFFSET → 通道 → 目标端口。
/// 保证不穿任何卡片正文（含源/目标表）：仅允许合法端口出口接触，正文为障碍。
/// 用空间查询限定障碍范围，不逐边遍历全库。候选失败不接收穿卡路径，改确定性外侧绕行。
/// `channel_hint` 按稳定关系身份分配（不在可见边集合变化时改变）。
#[allow(clippy::too_many_arguments)]
fn route_field_edge(
    a: ErAnchor,
    b: ErAnchor,
    from_view: &ErNodeView,
    to_view: &ErNodeView,
    grid: &ErNodeGrid,
    node_views: &[ErNodeView],
    channel_hint: usize,
) -> Vec<(f32, f32)> {
    let is_self = from_view.idx == to_view.idx;
    let side_gap = channel_hint as f32 * 7.0;
    let fr = from_view.x + from_view.width;
    let tr = to_view.x + to_view.width;

    if is_self {
        // 自关联：两端都在右侧边界。路径：右端口 → 右走 out → 右侧竖直通道 → 到目标右端口。
        let out = fr + PORT_OFFSET + side_gap;
        let (ya, yb) = (a.y, b.y);
        let path = if (ya - yb).abs() < 0.5 {
            let dy = 8.0;
            vec![
                (a.x, ya),
                (out, ya),
                (out, ya + dy),
                (fr + PORT_OFFSET * 2.0 + side_gap, ya + dy),
                (fr + PORT_OFFSET * 2.0 + side_gap, ya),
                (out, ya),
                (b.x, yb),
            ]
        } else {
            vec![(a.x, ya), (out, ya), (out, yb), (b.x, yb)]
        };
        return path;
    }

    let a_out_right = a.x > from_view.x;
    let b_out_right = b.x > to_view.x;
    let a_exit = if a_out_right {
        a.x + PORT_OFFSET
    } else {
        a.x - PORT_OFFSET
    };
    let b_enter = if b_out_right {
        b.x + PORT_OFFSET
    } else {
        b.x - PORT_OFFSET
    };

    // 校验整条折线不穿任一卡正文（除两端卡允许端口出口接触）。
    fn path_clear(
        cand: &[(f32, f32)],
        from_view: &ErNodeView,
        to_view: &ErNodeView,
        grid: &ErNodeGrid,
        node_views: &[ErNodeView],
    ) -> bool {
        for w in cand.windows(2) {
            let (ax, ay, bx, by) = (w[0].0, w[0].1, w[1].0, w[1].1);
            let (x0, x1) = (ax.min(bx), ax.max(bx));
            let (y0, y1) = (ay.min(by), ay.max(by));
            for &ni in &grid.query(x0 - 0.5, y0 - 0.5, x1 + 0.5, y1 + 0.5) {
                if ni == from_view.idx || ni == to_view.idx {
                    continue;
                }
                let v = &node_views[ni];
                let vw = v.x + v.width;
                let vbtm = v.y + v.height;
                if v.x <= x1
                    && vw >= x0
                    && v.y <= y1
                    && vbtm >= y0
                    && segment_intersects_rect(ax, ay, bx, by, v.x, v.y, vw, vbtm)
                {
                    return false;
                }
            }
        }
        true
    }

    // 正交折线底稿：水平出源卡 → 竖直降到目标行（x 停在源卡外的出走列）→ 水平进目标端口。
    let horizontally_clear = fr <= to_view.x || tr <= from_view.x;
    let base_cand = vec![(a.x, a.y), (a_exit, a.y), (a_exit, b.y), (b.x, b.y)];
    if horizontally_clear && path_clear(&base_cand, from_view, to_view, grid, node_views) {
        return base_cand;
    }

    // 横向错开：两卡间隙竖直通道（分多次外移，避开中间卡）。
    let mut candidates: Vec<Vec<(f32, f32)>> = Vec::new();
    if horizontally_clear {
        let (gap_l, gap_r) = if fr <= to_view.x {
            (fr, to_view.x)
        } else if tr <= from_view.x {
            (tr, from_view.x)
        } else {
            (0.0, 0.0)
        };
        let base = (gap_l + gap_r) / 2.0;
        for o in [0.0f32, 6.0, -6.0, 16.0, -16.0] {
            let cx = base + o + (channel_hint as f32);
            candidates.push(vec![
                (a.x, a.y),
                (a_exit, a.y),
                (cx, a.y),
                (cx, b.y),
                (b_enter, b.y),
                (b.x, b.y),
            ]);
        }
    } else {
        // 横向重叠：走两卡右外侧通道（绕开正文；出口默认右侧）。
        let out_r = fr.max(tr) + PORT_OFFSET + side_gap;
        candidates.push(vec![
            (a.x, a.y),
            (a_exit, a.y),
            (out_r, a.y),
            (out_r, b.y),
            (b_enter, b.y),
            (b.x, b.y),
        ]);
    }

    for cand in candidates {
        if path_clear(&cand, from_view, to_view, grid, node_views) {
            return cand;
        }
    }
    // 预算用尽（间隙通道全被障碍占用）：在有限预算内做确定性外侧绕行。
    fn count_crossings(
        cand: &[(f32, f32)],
        from_view: &ErNodeView,
        to_view: &ErNodeView,
        grid: &ErNodeGrid,
        node_views: &[ErNodeView],
    ) -> usize {
        let mut n = 0;
        for w in cand.windows(2) {
            let (ax, ay, bx, by) = (w[0].0, w[0].1, w[1].0, w[1].1);
            let (x0, x1) = (ax.min(bx), ax.max(bx));
            let (y0, y1) = (ay.min(by), ay.max(by));
            for &ni in &grid.query(x0 - 0.5, y0 - 0.5, x1 + 0.5, y1 + 0.5) {
                if ni == from_view.idx || ni == to_view.idx {
                    continue;
                }
                let v = &node_views[ni];
                let vw = v.x + v.width;
                let vbtm = v.y + v.height;
                if v.x <= x1
                    && vw >= x0
                    && v.y <= y1
                    && vbtm >= y0
                    && segment_intersects_rect(ax, ay, bx, by, v.x, v.y, vw, vbtm)
                {
                    n += 1;
                }
            }
        }
        n
    }
    fn detour_path(
        a: ErAnchor,
        b: ErAnchor,
        a_exit: f32,
        b_enter: f32,
        lane_x: f32,
        mid_y: f32,
    ) -> Vec<(f32, f32)> {
        vec![
            (a.x, a.y),
            (a_exit, a.y),
            (a_exit, mid_y),
            (lane_x, mid_y),
            (lane_x, b.y),
            (b_enter, b.y),
            (b.x, b.y),
        ]
    }
    let mut lanes: Vec<f32> = Vec::new();
    let mut add_lane = |x: f32| {
        let x = x + (channel_hint as f32);
        if !lanes.contains(&x) {
            lanes.push(x);
        }
    };
    let right_max = (from_view.x + from_view.width).max(to_view.x + to_view.width);
    let (left_min, right_max) = (from_view.x.min(to_view.x), right_max);
    for k in 0..3 {
        add_lane(left_min - PORT_OFFSET - k as f32 * 14.0);
        add_lane(right_max + PORT_OFFSET + k as f32 * 14.0);
    }
    if let Some((gl, gr)) = if fr <= to_view.x {
        Some((fr, to_view.x))
    } else if tr <= from_view.x {
        Some((tr, from_view.x))
    } else {
        None
    } {
        let base = (gl + gr) / 2.0;
        for o in [-32.0f32, 32.0, -64.0, 64.0] {
            add_lane(base + o);
        }
    }
    let (bx0, bx1) = (
        a.x.min(b.x) - PORT_OFFSET,
        a.x.max(b.x).max(fr).max(tr) + PORT_OFFSET,
    );
    let (by0, by1) = (a.y.min(b.y), a.y.max(b.y));
    let mut obs_top = f32::NEG_INFINITY;
    let mut obs_bot = f32::INFINITY;
    for &ni in &grid.query(bx0, by0, bx1, by1) {
        if ni == from_view.idx || ni == to_view.idx {
            continue;
        }
        let v = &node_views[ni];
        if v.x + v.width >= bx0 && v.x <= bx1 {
            obs_top = obs_top.max(v.y + v.height);
            obs_bot = obs_bot.min(v.y);
        }
    }
    let mut bands: Vec<f32> = vec![a.y, b.y];
    if obs_top.is_finite() {
        bands.push(obs_top + 24.0);
    }
    if obs_bot.is_finite() {
        bands.push(obs_bot - 24.0);
    }
    bands.dedup();
    let mut best: Option<(Vec<(f32, f32)>, usize)> = None;
    'outer: for cx in &lanes {
        for &my in &bands {
            let cand = detour_path(a, b, a_exit, b_enter, *cx, my);
            if path_clear(&cand, from_view, to_view, grid, node_views) {
                best = Some((cand, 0));
                break 'outer;
            }
            let c = count_crossings(&cand, from_view, to_view, grid, node_views);
            if best.as_ref().map(|b| c < b.1).unwrap_or(true) {
                best = Some((cand, c));
            }
        }
    }
    match best {
        Some((p, _)) => p,
        None => {
            let out_r = right_max + PORT_OFFSET + 6.0 + side_gap;
            vec![
                (a.x, a.y),
                (a_exit, a.y),
                (out_r, a.y),
                (out_r, b.y),
                (b_enter, b.y),
                (b.x, b.y),
            ]
        }
    }
}

/// 单帧物化结果：可见节点 + 可见折线。
struct ErFrame {
    node_views: Rc<Vec<ErNodeView>>,
    visible_nodes: Vec<usize>,
    edge_views: Rc<Vec<ErEdgeView>>,
}

impl ErScene {
    /// 由环境 + 视口物化本帧：网格查询可见节点；路由结果走缓存（坐标/滚动增量失效，
    /// pan/zoom/选中不触发重路由），每帧仅按路径真实包围盒裁剪。
    fn materialize(&self, env: &ErEnv, vp: ErViewport, cw: f32, ch: f32) -> ErFrame {
        let scale = vp.safe_scale();
        let lod = ErLod::from_scale(scale);
        let minimal = lod == ErLod::Minimal;
        let node_views = Rc::new(self.node_views(env));
        let (wx0, wy0, wx1, wy1) = vp.visible_world_bounds(cw, ch);

        // 路由缓存：几何未变直接复用；仅坐标/滚动变化时增量重路由受影响边。
        let (grid, routed, new_cache) = {
            let cache = self.route_cache.borrow();
            match cache.as_ref().filter(|c| c.minimal == minimal) {
                Some(c) if c.positions == env.positions && c.scrolls == env.scrolls => {
                    (c.grid.clone(), c.routed.clone(), None)
                }
                Some(c) => {
                    let grid = self.grid_for(&node_views);
                    let mut routed_vec = (*c.routed).clone();
                    // 坐标/滚动变化的节点：其 incident 边必重路由。
                    let mut changed: Vec<usize> = Vec::new();
                    let mut changed_set = BTreeSet::new();
                    for i in 0..node_views.len() {
                        let pos_changed = c.positions.get(i) != env.positions.get(i);
                        let scroll_changed = c.scrolls.get(i) != env.scrolls.get(i);
                        if pos_changed || scroll_changed {
                            changed.push(i);
                            changed_set.insert(i);
                        }
                    }
                    // 位置变化节点的旧/新矩形会遮挡或放行原本穿过它的路径。
                    let moved_rects: Vec<fluxdb_app::ErRect> = changed
                        .iter()
                        .filter(|&&i| c.positions.get(i) != env.positions.get(i))
                        .flat_map(|&i| {
                            let new_v = &node_views[i];
                            let mut rects = vec![fluxdb_app::ErRect {
                                x: new_v.x,
                                y: new_v.y,
                                w: new_v.width,
                                h: new_v.height,
                            }
                            .inflate(PORT_OFFSET)];
                            if let Some(&(ox, oy)) = c.positions.get(i) {
                                rects.push(
                                    fluxdb_app::ErRect {
                                        x: ox,
                                        y: oy,
                                        w: new_v.width,
                                        h: new_v.height,
                                    }
                                    .inflate(PORT_OFFSET),
                                );
                            }
                            rects
                        })
                        .collect();
                    for (ei, e) in self.edges.iter().enumerate() {
                        let endpoint_changed =
                            changed_set.contains(&e.from_idx) || changed_set.contains(&e.to_idx);
                        let blocked_changed = if endpoint_changed || moved_rects.is_empty() {
                            endpoint_changed
                        } else {
                            let bbox = edge_bbox(&routed_vec[ei].points);
                            moved_rects.iter().any(|r| {
                                bbox.0 <= r.right()
                                    && bbox.2 >= r.x
                                    && bbox.1 <= r.bottom()
                                    && bbox.3 >= r.y
                            })
                        };
                        if blocked_changed {
                            routed_vec[ei] = self.route_edge(ei, &node_views, &grid, lod);
                        }
                    }
                    let routed = Rc::new(routed_vec);
                    let cache = ErRouteCache {
                        positions: env.positions.clone(),
                        scrolls: env.scrolls.clone(),
                        minimal,
                        grid: grid.clone(),
                        routed: routed.clone(),
                    };
                    (grid, routed, Some(cache))
                }
                None => {
                    let grid = self.grid_for(&node_views);
                    let routed = Rc::new(self.route_all_edges(&node_views, &grid, lod));
                    let cache = ErRouteCache {
                        positions: env.positions.clone(),
                        scrolls: env.scrolls.clone(),
                        minimal,
                        grid: grid.clone(),
                        routed: routed.clone(),
                    };
                    (grid, routed, Some(cache))
                }
            }
        };
        if let Some(cache) = new_cache {
            *self.route_cache.borrow_mut() = Some(cache);
        }

        let mut visible_nodes: Vec<usize> = grid
            .query(wx0, wy0, wx1, wy1)
            .into_iter()
            .filter(|&i| {
                let v = &node_views[i];
                v.x + v.width >= wx0 && v.x <= wx1 && v.y + v.height >= wy0 && v.y <= wy1
            })
            .collect();
        visible_nodes.sort_unstable();

        // 真实路径包围盒裁剪：两端屏外但绕行路径可见时仍绘制；路径未穿视口则跳过。
        let mut edge_views = Vec::with_capacity(routed.len());
        for ev in routed.iter() {
            let (px0, py0, px1, py1) = edge_bbox(&ev.points);
            if px1 < wx0 || px0 > wx1 || py1 < wy0 || py0 > wy1 {
                continue;
            }
            edge_views.push(ev.clone());
        }
        ErFrame {
            node_views,
            visible_nodes,
            edge_views: Rc::new(edge_views),
        }
    }

    /// 路由全部边（无视口预剔除，供缓存整帧复用）。
    fn route_all_edges(
        &self,
        node_views: &[ErNodeView],
        grid: &ErNodeGrid,
        lod: ErLod,
    ) -> Vec<ErEdgeView> {
        let mut edge_views = Vec::with_capacity(self.edges.len());
        for ei in 0..self.edges.len() {
            edge_views.push(self.route_edge(ei, node_views, grid, lod));
        }
        edge_views
    }

    /// 路由单条边（增量路由与全量路由共用同一几何规则）。
    fn route_edge(
        &self,
        ei: usize,
        node_views: &[ErNodeView],
        grid: &ErNodeGrid,
        lod: ErLod,
    ) -> ErEdgeView {
        let e = &self.edges[ei];
        let (fv, tv) = (&node_views[e.from_idx], &node_views[e.to_idx]);
        // 端口侧别：
        // - 自关联：两端接同一侧（右侧），路径在卡片外侧竖直通道。
        // - 普通边：目标在右 → 出口右/入口左；否则反向。
        let from_right = e.from_idx == e.to_idx || tv.x + tv.width > fv.x;
        let overlaps = fv.x + fv.width > tv.x && tv.x + tv.width > fv.x;
        let to_right = if e.from_idx == e.to_idx || overlaps {
            true
        } else {
            !from_right
        };
        let a = resolve_anchor(&self.nodes[e.from_idx], fv, e.from_column, from_right, lod);
        let b = resolve_anchor(&self.nodes[e.to_idx], tv, e.to_column, to_right, lod);
        let points = route_field_edge(a, b, fv, tv, grid, node_views, e.channel_seq);
        ErEdgeView {
            idx: ei,
            points: Rc::from(points),
            from_idx: e.from_idx,
            to_idx: e.to_idx,
            from_anchor: a,
            to_anchor: b,
            logical_rel_id: e.logical_rel_id.clone(),
            is_logical: e.is_logical,
            from_card: e.from_card,
            to_card: e.to_card,
            desc: e.desc.clone(),
        }
    }
}

/// 折线世界包围盒 (min_x, min_y, max_x, max_y)。
fn edge_bbox(points: &[(f32, f32)]) -> (f32, f32, f32, f32) {
    let mut px0 = f32::INFINITY;
    let mut py0 = f32::INFINITY;
    let mut px1 = f32::NEG_INFINITY;
    let mut py1 = f32::NEG_INFINITY;
    for &(x, y) in points {
        px0 = px0.min(x);
        py0 = py0.min(y);
        px1 = px1.max(x);
        py1 = py1.max(y);
    }
    (px0, py0, px1, py1)
}

/// 由桌面可变状态构建本帧环境（坐标/滚动/选中/固定，按稳定表身份读取）。
/// 缺坐标的表（布局未及）回退到临时网格位，保证可访问。
fn build_env(
    scene: &ErScene,
    tab: TabId,
    positions: &BTreeMap<String, (f32, f32)>,
    scrolls: &BTreeMap<(TabId, String), f32>,
    selected: Option<&str>,
    pinned: &BTreeSet<String>,
) -> ErEnv {
    let pos: Vec<(f32, f32)> = scene
        .nodes
        .iter()
        .map(|m| {
            positions
                .get(&m.name)
                .copied()
                .unwrap_or_else(|| fallback_grid_pos(m.idx))
        })
        .collect();
    let sc: Vec<f32> = scene
        .nodes
        .iter()
        .map(|m| scrolls.get(&(tab, m.name.clone())).copied().unwrap_or(0.0))
        .collect();
    let sel = selected.and_then(|name| {
        scene
            .nodes
            .iter()
            .find(|m| m.name == name)
            .map(|m| m.idx)
    });
    let _ = pinned; // 固定语义在 app 层（布局应用保留坐标）；环境内不参与几何。
    ErEnv {
        positions: pos,
        scrolls: sc,
        selected: sel,
    }
}

/// 布局未及时的临时网格位（可操作的概览排列）。
fn fallback_grid_pos(idx: usize) -> (f32, f32) {
    const COLS: usize = 5;
    (
        64.0 + (idx % COLS) as f32 * (NODE_WIDTH + 72.0),
        64.0 + (idx / COLS) as f32 * (card_height(ErLoadStatus::Loaded, MAX_FIELD_ROWS) + 44.0),
    )
}

#[cfg(test)]
mod er_scene_tests {
    use super::*;

    fn table(name: &str, columns: &[&str]) -> ErGraphData {
        let reference = fluxdb_core::ErTableRef {
            database: "db".to_string(),
            schema: None,
            name: name.to_string(),
        };
        ErGraphData {
            tables: vec![fluxdb_core::ErTableNode {
                name: name.to_string(),
                reference,
                comment: None,
                stable: None,
                status: ErLoadStatus::Loaded,
                columns: columns
                    .iter()
                    .map(|c| fluxdb_core::ErColumn {
                        name: (*c).to_string(),
                        type_name: Some("int".to_string()),
                        primary_key: *c == "id",
                        nullable: *c != "id",
                        stable: None,
                    })
                    .collect(),
            }],
            edges: Vec::new(),
            relation_status: ErLoadStatus::Loaded,
        }
    }

    fn edge(from: &str, from_col: &str, to: &str, to_col: &str) -> fluxdb_core::ErForeignKeyEdge {
        let reference = |name: &str| fluxdb_core::ErTableRef {
            database: "db".to_string(),
            schema: None,
            name: name.to_string(),
        };
        fluxdb_core::ErForeignKeyEdge {
            name: format!("fk_{from}_{to}"),
            from_table: from.to_string(),
            from_column: from_col.to_string(),
            to_table: to.to_string(),
            to_column: to_col.to_string(),
            from_reference: reference(from),
            to_reference: reference(to),
        }
    }

    fn two_table_scene() -> (ErScene, ErEnv) {
        let mut graph = table("customers", &["id", "name"]);
        let orders = table("orders", &["id", "customer_id"]);
        graph.tables.extend(orders.tables);
        graph.edges.push(edge("orders", "customer_id", "customers", "id"));
        let mut layout = ErLayoutResult::new();
        layout.insert("customers".to_string(), (64.0, 64.0, 0));
        layout.insert("orders".to_string(), (412.0, 64.0, 0));
        let scene = build_er_scene(&graph, &layout, &BTreeMap::new());
        let env = ErEnv {
            positions: vec![(64.0, 64.0), (412.0, 64.0)],
            scrolls: vec![0.0, 0.0],
            selected: None,
        };
        (scene, env)
    }

    #[test]
    fn world_geometry_stays_fixed_and_minimal_lod_uses_bottom_anchor() {
        let (scene, env) = two_table_scene();
        let full = scene.materialize(
            &env,
            ErViewport {
                pan_x: 0.0,
                pan_y: 0.0,
                scale: 1.0,
            },
            1200.0,
            800.0,
        );
        assert_eq!(full.node_views[0].width, NODE_WIDTH);
        assert_eq!(full.edge_views[0].from_anchor.kind, ErAnchorKind::Field);

        let minimal = scene.materialize(
            &env,
            ErViewport {
                pan_x: 0.0,
                pan_y: 0.0,
                scale: ER_MIN_SCALE,
            },
            1200.0,
            800.0,
        );
        assert_eq!(minimal.node_views[0].width, NODE_WIDTH);
        assert_eq!(minimal.node_views[0].height, full.node_views[0].height);
        assert_eq!(
            minimal.edge_views[0].from_anchor.kind,
            ErAnchorKind::SummaryBottom
        );
        assert_eq!(minimal.edge_views[0].from_anchor.y, 64.0 + full.node_views[0].height);
    }

    #[test]
    fn minimap_fit_keeps_aspect_and_marks_dedupe() {
        // 窄高世界等比居中留白，不拉伸成满宽。
        let (scale, off_x, off_y) = er_minimap_transform(0.0, 0.0, 100.0, 1000.0, 180.0, 120.0);
        assert!((scale - 0.1).abs() < 1e-4);
        assert!((off_x - 85.0).abs() < 0.5);
        assert!((off_y - 10.0).abs() < 0.5);

        let cell = 2.0_f32;
        let gw = (180.0 / cell).ceil() as usize;
        let gh = (120.0 / cell).ceil() as usize;
        let mut occ = vec![false; gw * gh];
        // 重叠矩形只标记一次，不叠出更深的颜色。
        er_minimap_mark(&mut occ, gw, gh, cell, (0.0, 0.0, 8.0, 8.0));
        er_minimap_mark(&mut occ, gw, gh, cell, (2.0, 2.0, 8.0, 8.0));
        let filled = occ.iter().filter(|&&v| v).count();
        assert_eq!(filled, 4 * 4);
        assert!(occ[0] && occ[3 * gw + 3]);
    }

    #[test]
    fn pan_and_zoom_reuse_route_cache() {
        let (scene, env) = two_table_scene();
        let frame1 = scene.materialize(
            &env,
            ErViewport {
                pan_x: 0.0,
                pan_y: 0.0,
                scale: 1.0,
            },
            1200.0,
            800.0,
        );
        let frame2 = scene.materialize(
            &env,
            ErViewport {
                pan_x: 120.0,
                pan_y: -40.0,
                scale: 1.5,
            },
            1200.0,
            800.0,
        );
        assert!(Rc::ptr_eq(
            &frame1.edge_views[0].points,
            &frame2.edge_views[0].points
        ));
    }

    #[test]
    fn moving_one_table_only_reroutes_incident_edges() {
        let mut graph = table("a", &["id"]);
        graph.tables.extend(table("b", &["id", "a_id"]).tables);
        graph.tables.extend(table("c", &["id"]).tables);
        graph.tables.extend(table("d", &["id", "c_id"]).tables);
        graph.edges.push(edge("b", "a_id", "a", "id"));
        graph.edges.push(edge("d", "c_id", "c", "id"));
        let mut layout = ErLayoutResult::new();
        for (i, name) in ["a", "c", "b", "d"].iter().enumerate() {
            layout.insert((*name).to_string(), (64.0 + i as f32 * 320.0, 96.0, i as i32));
        }
        let scene = build_er_scene(&graph, &layout, &BTreeMap::new());
        let mut env = ErEnv {
            positions: vec![
                (64.0, 96.0),
                (64.0 + 320.0, 96.0),
                (64.0 + 640.0, 96.0),
                (64.0 + 960.0, 96.0),
            ],
            scrolls: vec![0.0; 4],
            selected: None,
        };
        let vp = ErViewport {
            pan_x: 0.0,
            pan_y: 0.0,
            scale: 1.0,
        };
        let frame1 = scene.materialize(&env, vp, 1600.0, 900.0);
        let unrelated_before = frame1.edge_views[1].points.clone();
        env.positions[0].1 += 80.0;
        let frame2 = scene.materialize(&env, vp, 1600.0, 900.0);
        assert!(!Rc::ptr_eq(
            &frame1.edge_views[0].points,
            &frame2.edge_views[0].points
        ));
        assert!(Rc::ptr_eq(&unrelated_before, &frame2.edge_views[1].points));
    }

    #[test]
    fn cardinality_mark_does_not_guess_unknown_bounds() {
        use fluxdb_core::ErCardinalityBound::{Many, One, Unknown, Zero};
        let card = |min, max| fluxdb_core::ErCardinality { min, max };
        assert_eq!(
            er_cardinality_mark(&card(One, One)),
            ErCardinalityMark::One
        );
        assert_eq!(
            er_cardinality_mark(&card(Zero, One)),
            ErCardinalityMark::ZeroOrOne
        );
        assert_eq!(
            er_cardinality_mark(&card(Zero, Many)),
            ErCardinalityMark::Many
        );
        assert_eq!(
            er_cardinality_mark(&card(Unknown, Unknown)),
            ErCardinalityMark::None
        );
        assert_eq!(
            er_cardinality_mark(&card(Unknown, One)),
            ErCardinalityMark::None
        );
    }
}
