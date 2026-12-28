// 终端（Redis CLI / MongoDB CLI）能力：有界投影终端语义状态，整行命令提交走既有终端组件。

use crate::TabKind;
use fluxdb_app::{CandidateEffect, PageId, PageKind};
use fluxdb_core::ToolRisk;
use fluxdb_core::terminal::TerminalSessionState;

use super::super::frame::{SurfaceProjection, SurfaceScope};
use super::super::model::{ActionDescriptor, SemanticNode, SemanticRole};
use super::super::policy::truncate_chars;
use super::super::registry::{
    ActionContext, Capability, CapabilityAction, CapabilityResult, SurfaceRead,
};

pub struct TerminalCapability;

const MAX_COMMAND_CHARS: usize = 4_000;
const MAX_VISIBLE_TRANSCRIPT: usize = 30;
const MAX_TRANSCRIPT_TEXT_CHARS: usize = 500;

fn state_name(state: TerminalSessionState) -> &'static str {
    match state {
        TerminalSessionState::Connecting => "connecting",
        TerminalSessionState::PtyRunning => "starting",
        TerminalSessionState::Ready => "ready",
        TerminalSessionState::Busy => "busy",
        TerminalSessionState::AwaitingConfirmation => "awaiting_confirmation",
        TerminalSessionState::Exited => "exited",
        TerminalSessionState::Failed => "failed",
    }
}

fn transcript_kind_name(kind: fluxdb_core::terminal::TerminalTranscriptKind) -> &'static str {
    use fluxdb_core::terminal::TerminalTranscriptKind as Kind;
    match kind {
        Kind::System => "system",
        Kind::Prompt => "prompt",
        Kind::Command => "command",
        Kind::Output => "output",
        Kind::Error => "error",
        Kind::Notice => "notice",
        Kind::Blank => "blank",
    }
}

impl Capability for TerminalCapability {
    fn scope(&self, surface: &SurfaceRead<'_>) -> Option<SurfaceScope> {
        let (page, kind) = match &surface.tab.kind {
            TabKind::RedisCli(_) => (
                PageId::new(format!("redis-cli:{}", surface.tab.id.0)),
                PageKind::Redis,
            ),
            TabKind::MongoCli(_) => (
                PageId::new(format!("mongo-cli:{}", surface.tab.id.0)),
                PageKind::Mongo,
            ),
            _ => return None,
        };
        let busy = surface
            .app
            .terminal_sessions
            .get(&surface.tab.id)
            .map(|entity| entity.read(surface.cx))
            .is_some_and(|session| {
                matches!(
                    session.state,
                    TerminalSessionState::Busy | TerminalSessionState::AwaitingConfirmation
                )
            });
        Some(SurfaceScope {
            page,
            kind,
            title: surface.tab.title.clone(),
            busy,
        })
    }

    fn project(
        &self,
        surface: &SurfaceRead<'_>,
        scope: &SurfaceScope,
        out: &mut SurfaceProjection,
    ) {
        let tab_id = surface.tab.id;
        let (connection_id, database) = match &surface.tab.kind {
            TabKind::RedisCli(cli) => (cli.connection_id.0, cli.database.to_string()),
            TabKind::MongoCli(cli) => (cli.connection_id.0, cli.database.clone()),
            _ => return,
        };
        out.state
            .insert("connection_id".into(), serde_json::json!(connection_id));
        out.state.insert(
            "database".into(),
            serde_json::json!(truncate_chars(&database, 200)),
        );

        let session = surface
            .app
            .terminal_sessions
            .get(&tab_id)
            .map(|entity| entity.read(surface.cx));
        let available = session.is_some_and(|session| session.transport.is_some());
        let status = session
            .map(|session| state_name(session.state))
            .unwrap_or("unavailable");
        let input_line = session
            .map(|session| truncate_chars(&session.current_input_line(), 1_000))
            .unwrap_or_default();
        let pending_dangerous = session.and_then(|session| {
            session
                .pending_dangerous
                .as_deref()
                .map(|line| truncate_chars(line, 1_000))
        });
        let transcript_total = session.map(|session| session.transcript.len()).unwrap_or(0);
        let transcript = session
            .map(|session| {
                let start = session
                    .transcript
                    .len()
                    .saturating_sub(MAX_VISIBLE_TRANSCRIPT);
                session.transcript[start..]
                    .iter()
                    .map(|entry| {
                        serde_json::json!({
                            "kind": transcript_kind_name(entry.kind),
                            "text": truncate_chars(&entry.text, MAX_TRANSCRIPT_TEXT_CHARS),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let can_run = session.is_some_and(|session| {
            session.transport.is_some()
                && matches!(session.state, TerminalSessionState::Ready)
                && session.pending_dangerous.is_none()
                && session.current_input_line().trim().is_empty()
        });

        out.state
            .insert("available".into(), serde_json::json!(available));
        out.state.insert("status".into(), serde_json::json!(status));
        out.state
            .insert("ready".into(), serde_json::json!(status == "ready"));
        out.state
            .insert("can_run_command".into(), serde_json::json!(can_run));
        out.state
            .insert("input_line".into(), serde_json::json!(input_line));
        out.state.insert(
            "pending_dangerous".into(),
            serde_json::json!(pending_dangerous),
        );
        out.state.insert(
            "transcript_total".into(),
            serde_json::json!(transcript_total),
        );
        out.state
            .insert("transcript".into(), serde_json::json!(transcript));

        let mut command = SemanticNode::new("terminal-command", SemanticRole::Section, "终端命令");
        command.value = Some(truncate_chars(&format!("{status} · {input_line}"), 200));
        command.state.enabled = can_run && !scope.busy;
        if command.state.enabled {
            command.actions.push(ActionDescriptor {
                op: "run_terminal_command".into(),
                title: "在终端执行命令".into(),
                args: serde_json::json!({}),
                args_schema: serde_json::json!({
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["command"],
                    "properties": {
                        "command": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": MAX_COMMAND_CHARS
                        }
                    }
                }),
                effect: CandidateEffect::ExternalSideEffect,
                risk: ToolRisk::Write,
                object: None,
                confirm: None,
            });
        }
        out.nodes.push(command);

        let mut transcript_node =
            SemanticNode::new("terminal-transcript", SemanticRole::Section, "终端输出");
        transcript_node.value = Some(format!("{transcript_total} 条记录"));
        out.nodes.push(transcript_node);
    }

    fn handles(&self, op: &str, page_kind: PageKind) -> bool {
        matches!(page_kind, PageKind::Redis | PageKind::Mongo) && op == "run_terminal_command"
    }

    fn invoke(
        &self,
        action: &CapabilityAction,
        ctx: &mut ActionContext<'_, '_>,
    ) -> CapabilityResult {
        let tab_id = ctx.tab_id;
        let Some(entity) = ctx.app.terminal_sessions.get(&tab_id).cloned() else {
            return CapabilityResult::rejected("终端会话尚未建立");
        };
        let Some(command) = action.args.get("command").and_then(|value| value.as_str()) else {
            return CapabilityResult::rejected("终端命令参数无效");
        };
        let command = command.trim();
        if command.is_empty() || command.chars().count() > MAX_COMMAND_CHARS {
            return CapabilityResult::rejected("终端命令为空或过长");
        }
        let ActionContext { cx, .. } = ctx;
        let result = entity.update(&mut **cx, |session, cx| {
            session.submit_command_line(command, cx)
        });
        match result {
            Ok(()) => {
                CapabilityResult::ok(format!("已提交终端命令：{}", truncate_chars(command, 200)))
            }
            Err(reason) => CapabilityResult::rejected(reason),
        }
    }
}
