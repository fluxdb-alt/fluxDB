## 新功能

- **ClickHouse 支持**：新增 ClickHouse 连接器，支持 HTTP / HTTPS（8123 / 8443）、自定义 CA 与双向 TLS、SSH 隧道和只读连接；可浏览库、表、视图与字典对象，执行分页筛选排序查询、建库删库、CSV 导入与逻辑备份恢复。表设计器接入 ClickHouse 字段类型、`Nullable` 包装与 `ENGINE` / `ORDER BY` / `PARTITION BY` / `TTL` / `SETTINGS` 选项；数据编辑按整行值定位并校验唯一命中，支持历史、回滚与 `ALTER TABLE` mutation 语法。补全、查询计划、AI 页面上下文与受控执行同步接入 ClickHouse。
- **字典对象与备份恢复**：对象树将 Dictionary 引擎单独归类，可查看 DDL 并参与 AI 引用；备份按「字典 → 表 → 视图」排序，恢复先建字典再建依赖表。含外部数据源或凭据的字典跳过导出并提示，恢复校验只允许本机 ClickHouse 源的字典。
- **Excel 导入导出**：表数据与查询结果导出新增 XLSX，数字与布尔写入原生单元格，大整数和超长值避免精度丢失，空值保持为空；导入支持 `xlsx` / `xlsm` / `xls`，读取第一个工作表并转换日期、数字与布尔。
- **SQL 文件关联打开**：双击、拖拽或单实例转发 `.sql` 文件时统一在查询页签打开；三端声明打开方式（macOS UTI、Windows `OpenWithProgids`、Linux `MimeType`），并新增原生文件选择器与导入入口。
- **数据表格编辑增强**：支持左键拖拽矩形或整行框选、右键多选后按列批量填充；方向键移动当前格，`Shift` + 方向键扩展选区，`Esc` 清除当前筛选并保留排序；`Enter` 编辑当前格、`Shift+Enter` 打开全量/多行编辑器，右键菜单同步新增「编辑」。
- **Windows 便携模式**：`exe` 同级存在 `portable.ini` 时，数据、日志与单实例锁改到 `<exe>/data`，互斥量按数据目录隔离；便携模式禁用应用内更新并提示手动替换，Release 增加 Windows 便携 zip。
- **包管理器安装**：新增 Scoop 清单、Homebrew cask 与 apt 仓库；发布完成后自动刷新清单并开 PR，`.deb` 同步推送到 gh-pages apt 仓库。
- **个性化设置**：新增主题驱动的数据表格斑马纹开关与浅 / 中 / 深三档深度，列宽按内容自适应（默认关闭），SQL 编辑器行号可显隐，macOS 关闭主窗口可选择最小化到托盘或直接退出。

## 改进

- 标签栏右侧新增固定的「新建查询」按钮，标签溢出时仍可见；新开的数据表或查询标签会自动滚入可视区，且不干扰手动横向滚动。
- 数据表概览的名称与注释列支持拖动调整列宽，修改时间列自适应剩余宽度。
- 达梦设计表支持字符字段 `CHAR` / `BYTE` 长度单位，保存时保留原有单位。
- SQL 补全修复库限定符解析：ClickHouse / SQLite 的 `库.` 按 database 切换元数据桶，表清单隐藏物化视图内部表 `.inner_id.*`；ClickHouse 表名后补充 `PREWHERE` / `FINAL` / `SAMPLE` / `ARRAY JOIN` / `SETTINGS` 候选。
- 编辑器对超长单行强制软换行，避免首帧排版整行卡死；语句切分改为线性偏移换算并按 buffer 版本缓存，消除大文件下的 O(n²) 与每帧重切分。

## 修复

- 修复 ClickHouse 设计表的边界问题：复合类型切换后可正确取消可空，重命名 / 删除列同步排序键，非 MergeTree 不推导 `ORDER BY`，物化视图改用 `DROP TABLE`，`CHECK` 兼容无括号写法，标识符按大小写匹配并支持反斜杠转义。
- 修复达梦查询超时为 0 时误用 5 秒建连超时导致的 `-6852` 网络异常；外键元数据先做单表过滤，避免无外键表承担冷启动慢查询。
- 修复 Homebrew cask 使用已弃用 `postflight` 的问题，改用 `postflight_steps`。

## 已知限制

- ClickHouse 暂不支持事务与表级原子回滚、用户与权限管理、服务器进程面板、结构对比与同步、跨连接数据传输、非 MergeTree 表的行级更新 / 删除和物理备份；含外部数据源或凭据的字典 / 表 / 视图在备份时跳过。
- ClickHouse 逻辑备份没有跨对象一致快照，备份清单标记 `consistent=false`。
- Excel 导入只读取第一个工作表；Windows 便携模式不参与应用内更新，需手动替换程序文件。
- Scoop / Homebrew 清单与 apt 仓库由发布后的「Package Repositories」工作流刷新，需合并其自动 PR 后生效。
