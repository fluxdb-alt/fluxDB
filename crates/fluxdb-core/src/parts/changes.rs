#[derive(Clone, Debug, PartialEq)]
pub struct DataChangeSet {
    pub object: ObjectPath,
    pub inserts: Vec<Row>,
    pub updates: Vec<RowUpdate>,
    pub deletes: Vec<RowIdentity>,
    /// 插入行的写入意图，按 `inserts` 顺序与列序并行。
    ///
    /// `None` 表示旧语义（`non_null_insert_values`：NULL 视为省略 → DEFAULT），
    /// 供 MySQL / 未升级的调用方沿用；`Some` 时逐行携带三态
    /// `Default / Null / Value`，让 PG 能区分「写 DEFAULT」与「显式写 NULL」。
    /// 缺省为 `None`，保持既有所有构造点可编译、行为不变。
    pub insert_intents: Option<Vec<Vec<WriteValue>>>,
}

impl DataChangeSet {
    pub fn is_empty(&self) -> bool {
        self.inserts.is_empty() && self.updates.is_empty() && self.deletes.is_empty()
    }

    /// 返回第 `index` 行插入的写入意图；未提供 `insert_intents` 时退回「逐值写」。
    pub fn insert_intents_for(&self, index: usize) -> Option<&[WriteValue]> {
        self.insert_intents.as_ref().and_then(|rows| rows.get(index)).map(Vec::as_slice)
    }

    pub fn dirty_cell_count(&self) -> usize {
        let updated = self
            .updates
            .iter()
            .map(|update| update.cells.len())
            .sum::<usize>();

        self.inserts.len() + updated
    }
}

/// Hash 字段写入时对该字段 TTL 的处置方式。
///
/// Redis 7.4 起 `HSET` 会清掉字段原有的 TTL（等价于不带 KEEPTTL 的 SET），
/// 因此「只改值」必须显式声明 Keep 并由连接器补回，否则 TTL 会被静默抹掉。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum RedisHashFieldTtl {
    /// 保留字段原有 TTL：写入前读 HPTTL，写入后用 HPEXPIRE 补回。
    #[default]
    Keep,
    /// 清除 TTL，让字段变为永不过期（HPERSIST）。
    Persist,
    /// 设置为指定秒数（HEXPIRE）。
    Seconds(u64),
}

/// Redis 服务端三元版本号，用于字段级 TTL 等能力开关判定。
///
/// 字段级 TTL（HEXPIRE/HPEXPIRE/HPERSIST/HPTTL）自 Redis 7.4 起才可用，
/// 低版本执行会返回 unknown command 错误，因此 UI 需按版本决定是否放开 TTL 编辑。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct RedisServerVersion {
    /// 主版本号，如 `7`。
    pub major: u64,
    /// 次版本号，如 `4`。
    pub minor: u64,
    /// 修订号，如 `0`。
    pub patch: u64,
}

impl RedisServerVersion {
    /// 解析形如 `7.4.0` / `6.2.7` 的版本串。缺省位按 0 补齐；
    /// patch 前的 `-rc1` 等后缀容错（只取前导数字）。非法输入返回 `None`。
    pub fn parse(value: &str) -> Option<Self> {
        let mut parts = [0u64; 3];
        let mut count = 0usize;
        for part in value.split('.') {
            if count >= 3 {
                break;
            }
            // 取前导数字段：`7.4.0-rc1` 的 `0-rc1` 取 0。
            let digits: String = part
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if digits.is_empty() {
                return None;
            }
            parts[count] = digits.parse().ok()?;
            count += 1;
        }
        if count == 0 {
            return None;
        }
        Some(Self { major: parts[0], minor: parts[1], patch: parts[2] })
    }

    /// 是否不低于指定主/次版本（patch 不参与比较）。
    pub fn at_least(&self, major: u64, minor: u64) -> bool {
        self.major > major || (self.major == major && self.minor >= minor)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowUpdate {
    pub identity: RowIdentity,
    pub cells: Vec<CellUpdate>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CellUpdate {
    pub column: String,
    pub value: CellUpdateValue,
}

impl CellUpdate {
    /// 普通值写入：值就在内存里，按常规参数绑定即可。
    pub fn new(column: impl Into<String>, value: CellValue) -> Self {
        Self {
            column: column.into(),
            value: CellUpdateValue::Value(value),
        }
    }

    /// 流式写入：完整内容在受控内容存储里，必须按块追加。
    pub fn streamed(column: impl Into<String>, stream: StreamedValue) -> Self {
        Self {
            column: column.into(),
            value: CellUpdateValue::Stream(stream),
        }
    }
}

/// 一个待写单元格的内容来源。
///
/// 用枚举而不是「可选字段」，是为了让每个写入口在编译期就必须决定怎么处理
/// 流式值：漏掉分支编不过，不会出现「把占位值当成真数据绑进去」的静默损坏。
#[derive(Clone, Debug, PartialEq)]
pub enum CellUpdateValue {
    /// 内存里的完整值。
    Value(CellValue),
    /// 完整内容在受控内容存储里，只带不透明引用。
    Stream(StreamedValue),
}

impl CellUpdateValue {
    /// 展示、历史、预览、SQL 回顾能看到的**只有占位值**，绝不是权威内容。
    pub fn placeholder(&self) -> &CellValue {
        match self {
            Self::Value(value) => value,
            Self::Stream(stream) => &stream.placeholder,
        }
    }

    pub fn stream(&self) -> Option<&StreamedValue> {
        match self {
            Self::Stream(stream) => Some(stream),
            Self::Value(_) => None,
        }
    }
}

impl From<CellValue> for CellUpdateValue {
    fn from(value: CellValue) -> Self {
        Self::Value(value)
    }
}

/// 待写入的大字段内容引用。
///
/// 只保存不透明引用与字节数，**不保存文件路径**：事件、日志、快照与 AI 上下文
/// 都不得出现路径或正文。写入方按块从内容存储读取。
///
/// 完整内容由 [`StagedContent`] 持有：改动集被丢弃（提交成功清空、换页、关标签、
/// 用户重新替换同一格）时自动释放暂存内容，不需要在每个清理点单独记账。
#[derive(Clone, Debug)]
pub struct StreamedValue {
    pub staged: std::sync::Arc<StagedContent>,
    pub byte_length: u64,
    /// 内容种类决定连接器怎么追加：二进制按字节拼，文本必须落在 UTF-8 字符边界上，
    /// 并用文本拼接语法（SQLite 的 `||` 对 blob 会改类型，SQL Server 的 `.WRITE`
    /// 只对 binary 有明确的长度语义）。同一个上传入口因此要带上它。
    pub kind: LargeValueKind,
    /// 写入前/写入期间界面显示的值（只有类型与大小，不含正文）。
    pub placeholder: CellValue,
}

impl StreamedValue {
    pub fn content_id(&self) -> &str {
        &self.staged.content_id
    }
}

// 只按不透明引用比较：同一份内容的不同句柄不相等，避免改动集把两次上传当成同一个改动。
impl PartialEq for StreamedValue {
    fn eq(&self, other: &Self) -> bool {
        self.staged.content_id == other.staged.content_id
            && self.byte_length == other.byte_length
            && self.kind == other.kind
            && self.placeholder == other.placeholder
    }
}

impl StreamedValue {
    /// 把已暂存的内容包成待写入引用；`placeholder` 只用于界面/历史展示。
    pub fn new(
        staged: std::sync::Arc<StagedContent>,
        kind: LargeValueKind,
        placeholder: CellValue,
    ) -> Self {
        let byte_length = staged.byte_length;
        Self {
            staged,
            byte_length,
            kind,
            placeholder,
        }
    }

    /// 内容是否是文本（追加时必须按 UTF-8 字符边界切块）。
    pub fn is_text(&self) -> bool {
        !matches!(self.kind, LargeValueKind::Binary)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RowIdentity {
    pub values: BTreeMap<String, CellValue>,
}

/// 本地数据文件的轻量版本标记，用于保存前检测文件是否已被其他程序修改。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalFileStamp {
    pub len: u64,
    pub modified: Option<std::time::SystemTime>,
}

impl LocalFileStamp {
    pub fn from_metadata(metadata: &std::fs::Metadata) -> Self {
        Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserFacingError {
    pub title: String,
    pub message: String,
    pub detail: Option<String>,
    pub retryable: bool,
}

impl From<Error> for UserFacingError {
    fn from(error: Error) -> Self {
        let title = match error.kind {
            ErrorKind::Connection => "连接失败",
            ErrorKind::Authentication => "认证失败",
            ErrorKind::Permission => "权限不足",
            ErrorKind::Query => "查询失败",
            ErrorKind::Cancelled => "操作已取消",
            ErrorKind::Unsupported => "暂不支持",
            ErrorKind::Timeout => "连接超时",
            ErrorKind::Internal => "内部错误",
            ErrorKind::OutcomeUnknown => "结果未知",
        };

        Self {
            title: title.to_string(),
            message: error.message,
            detail: None,
            // 结果未知绝不标记可重试：用户点重试可能造成重复写入。
            retryable: matches!(
                error.kind,
                ErrorKind::Connection | ErrorKind::Cancelled | ErrorKind::Timeout
            ),
        }
    }
}
