## 新功能

- **HTTP / WebSocket 工作台**：内置接口请求工作台进入正式版，支持请求集合与文件夹、多环境变量与 Base URL、请求构建（Query 与 Header 表格 / 批量编辑、多种 Body、单请求超时 / 代理 / 重定向 / TLS / mTLS / Cookie Jar）、多种鉴权（Basic、Bearer、JWT Bearer、Digest、OAuth 1.0、OAuth 2.0、Hawk、AWS Signature、NTLM、API Key、Akamai EdgeGrid、ASAP）、响应耗时拆解、SSE 流式响应、Cookie 查看、查找替换、复制与保存。
- **脚本与环境变量**：前置 / 后置脚本支持 CommonJS、`pm` 接口与 `crypto-js`，提供脚本库与导入脚本；支持环境变量、集合 / 文件夹变量、全局参数与路径变量，环境 Base URL 自动注入为 `baseUrl`；全局网络配置统一在接口页的环境管理弹框中维护。
- **导入导出与代码片段**：支持 OpenAPI / Swagger、Postman、HAR、cURL、YApi 与自定义脚本导入，导入弹框采用两栏布局并支持文件拖放、导入预览、目标文件夹搜索、OpenAPI servers 切换与 HAR 过滤；支持导出 OpenAPI 3.1 / 3.0、Swagger 2.0、Postman、HTML；代码片段支持生成 cURL（含 Windows 版）与 Python requests。
- **WebSocket 调试**：支持 `ws://` / `wss://`、握手请求头、代理与 TLS 配置，文本 / 二进制消息收发、消息记录清空与连接状态展示。
- **AI Agent 与 MCP 接入 HTTP**：暴露已保存 HTTP 请求的检索、描述、发送与创建工具，内部 Agent 与 MCP 共享执行；Agent 可打开请求、切换环境、填写表单并发送，编辑冲突默认拒绝；写方法按策略进入审批流程，凭据不进入返回值与调用历史。
- **模块开关与工作台**：设置页新增功能模块开关，可分别启用 / 停用数据库客户端与 HTTP 接口；关闭后隐藏对应入口与设置分组、保留未保存标签页并提示，数据配置不删除。关闭数据库模块时同时隐藏数据库相关设置与 AI/MCP 数据库工具，并拒绝 MCP 数据库调用。工作台首页模块卡片按启用数量自适应列数，最近使用合并为跨模块可筛选列表。

## 改进

- 接口导入弹框支持记忆上次选择的来源、请求、脚本与目录策略。
- 设置页导航按模块分组，模块关闭时对应分组整体隐藏。
- HTTP 请求历史参数脱敏，避免敏感值写入记录与上下文。

## 修复

- 修复批量导入接口时同一微秒内 id 冲突导致请求被覆盖。
- 修复导入时 title 与 tag 同名产生重复文件夹。
- 修复 cURL 导入内容溢出。
