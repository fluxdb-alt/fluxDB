# HTTP / API 请求工作台

FluxDB 内置的 HTTP 客户端，用于调试 REST / WebSocket 接口、管理接口集合与环境变量，并支持接口文档导入导出。该功能自 `v0.1.24` 起随正式版本提供。

## 入口

- 左侧边栏「API 请求」模块可打开请求工作台、历史记录与集合。
- 顶部栏「新建 API 请求」或命令面板可新建请求标签页。
- 设置中可控制模块显隐；API 环境与全局网络配置在接口页的环境管理弹框中维护。

![工作台：数据库与 API 请求模块入口](screenshots/http/workbench.jpg)

## 请求构建

- 方法与 URL 分离编辑，支持环境 Host 与路径变量；URL 查询参数可表格编辑或批量文本编辑（逗号 / 冒号 / 等号三种格式）。
- 请求头支持表格与批量编辑，可查看发送时自动计算的请求头。
- 请求体支持 `none`、`form-data`、`x-www-form-urlencoded`、`raw`（JSON / XML / HTML / JavaScript / Text）与 `binary` 文件上传。
- 支持每请求独立的超时、代理、重定向、TLS 校验、mTLS 客户端证书和 Cookie jar 设置，也可继承全局网络配置。

## 鉴权

支持继承父级、无鉴权、Basic、Bearer、JWT Bearer、Digest、OAuth 1.0、OAuth 2.0、Hawk、AWS Signature、NTLM、API Key、Akamai EdgeGrid 与 ASAP。

## 响应查看

- 展示状态码、响应时间、响应大小、HTTP 版本与网络地址。
- 耗时分解：准备、DNS、TCP、TLS、等待（TTFB）、下载、处理。
- 支持响应头 / 响应体查看与查找替换、Cookie 查看、SSE 流式响应、复制与保存响应。

## 环境与变量

- 支持多环境 Base URL 与环境变量、集合 / 文件夹变量、全局参数和路径变量。
- 优先级：环境变量与脚本变量高于文件夹变量，请求自身同名请求头优先于文件夹头。
- 全局 Cookie Jar 可统一读取和保存 Cookie。

![环境变量管理：环境列表、Base URL 与变量](screenshots/http/env-manager.jpg)

## 脚本

- 前置 / 后置操作支持在线脚本（CommonJS）与脚本库复用，内置常用 `pm` 接口与 `crypto-js`。
- 支持脚本内修改请求、读取响应、写入变量，并在控制台查看日志与错误。
- 脚本库支持请求脚本与导入脚本：导入脚本可把任意输入转换为 OpenAPI 3，用于自定义导入。

## 导入导出

- 导入格式：OpenAPI、Swagger、Postman、HAR、cURL、YApi，以及自定义脚本。
- 导入时可选择按文档结构建文件夹、平铺或收进新建文件夹，并提供导入预览。
- 支持导出接口文档，按格式与范围选择接口。
- 代码片段支持生成 cURL（含 Windows 版本）与 Python requests。

![导入接口：OpenAPI 文件、导入选项与请求预览](screenshots/http/import.jpg)

## WebSocket

- 支持 `ws://` / `wss://` 连接、握手请求头、代理与 TLS 配置。
- 支持文本与二进制消息收发、消息记录清空与连接状态展示。

## 其他

![请求界面：集合、请求编辑与响应查看](screenshots/http/request.jpg)

- 请求集合、文件夹、历史记录、环境与脚本保存在本地数据目录；密码与敏感字段走现有加密存储。
- 支持工作区标签与草稿恢复。
- 接口导入弹框可记忆上次选择的来源与选项。
