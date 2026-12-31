# oracledb 本地补丁（11g 支持）

本目录是 crates.io `oracledb 26.0.0-beta.5` 的副本（UPL 1.0 / Apache 2.0），
通过根 `Cargo.toml` 的 `[patch.crates-io]` 使用。上游只支持 12c+，这里补上
Oracle 11g（实测 11.2.0.2 XE）所需的协议差异。升级上游版本时需重新应用以下改动。

| 文件 | 改动 |
| --- | --- |
| `src/constants.rs` | `PROTOCOL_VERSION_12` 降到 314（11.2 的协议版本）；新增 `TTC_SMALL_CHUNK_SIZE`（0x40）。 |
| `src/messages/connect.rs` | 新增协议版本 < 315 的 ACCEPT 包布局（SDU/TDU 为 u16、不同的偏移）。 |
| `src/messages/auth.rs` | 新增 11g O5LOGON 认证：`AUTH_VFR_DATA` 的 verifier 类型 `0x1B25` / `0xB152`，密钥为 `SHA1(password‖salt)` 补齐 24 字节，AES-192-CBC 交换会话密钥；12c 的 PBKDF2 路径保持不变。 |
| `src/messages/execute.rs` | `al8pidmlrc` / `al8pidmlrcl` 三字节块只在 TTC field version ≥ 12.1 时发送；11g 收到会报 ORA-03120。 |
| `src/response/error_info.rs` | 新增 11g 摘要/错误布局（无 end-of-response 前缀，`flags`/`user_cursor_options` 为单字节）。 |
| `src/client/capabilities.rs` | 从服务端 compile caps `[37] & 0x20` 读取 `use_big_clr_chunks`。 |
| `src/client/mod.rs` | 协议 < 315 时不调用 `set_full_packet_size`；把 `use_big_clr_chunks` 传给读写缓冲。 |
| `src/write_buffer.rs` / `src/read_buffer.rs` / `src/response/mod.rs` | 长值（>252 字节）的 CLR 分块：12c+ 用 ub4 长度 + 32767 字节块，11g 用 u8 长度 + 64 字节块。 |
| `Cargo.toml` | 新增 `md-5`、`sha1` 依赖（11g 认证用）。 |

回归：`crates/fluxdb-connectors/tests/oracle_live.rs` 全部 11 个用例在
Oracle 11.2.0.2 XE 上通过；12c+ 路径保持上游逻辑，由应用层的
`oracle_is_legacy` 分流目录列与分页语法。
