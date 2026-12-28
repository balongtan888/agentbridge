//! Small formatting helpers for the web UI.

use agentbridge_protocol::*;

pub fn status_label(s: SessionStatus) -> &'static str {
    match s {
        SessionStatus::Starting => "启动中",
        SessionStatus::Idle => "空闲",
        SessionStatus::Running => "运行中",
        SessionStatus::WaitingApproval => "等待审批",
        SessionStatus::Stopped => "已停止",
        SessionStatus::Error => "错误",
    }
}

pub fn status_class(s: SessionStatus) -> &'static str {
    match s {
        SessionStatus::Starting => "starting",
        SessionStatus::Idle => "idle",
        SessionStatus::Running => "running",
        SessionStatus::WaitingApproval => "waiting",
        SessionStatus::Stopped => "stopped",
        SessionStatus::Error => "error",
    }
}

pub fn tool_status_label(s: ToolStatus) -> &'static str {
    match s {
        ToolStatus::Pending => "等待中",
        ToolStatus::InProgress => "执行中",
        ToolStatus::Completed => "已完成",
        ToolStatus::Failed => "失败",
    }
}

pub fn tool_status_class(s: ToolStatus) -> &'static str {
    match s {
        ToolStatus::Pending => "pending",
        ToolStatus::InProgress => "progress",
        ToolStatus::Completed => "done",
        ToolStatus::Failed => "failed",
    }
}

pub fn approval_kind_label(k: ApprovalKind) -> &'static str {
    match k {
        ApprovalKind::Command => "执行命令",
        ApprovalKind::FileEdit => "修改文件",
        ApprovalKind::Permissions => "权限",
        ApprovalKind::Question => "提问",
    }
}

/// `2026-12-27T22:41:03.123Z` → `12-27 22:41`
pub fn short_time(iso: &str) -> String {
    if iso.len() >= 16 {
        format!("{} {}", &iso[5..10], &iso[11..16])
    } else {
        iso.to_string()
    }
}

pub fn full_time(iso: &str) -> String {
    iso.replace('T', " ").chars().take(19).collect()
}

pub fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push('…');
        out
    }
}

pub fn short_id(id: &str) -> String {
    id.chars().take(8).collect()
}

pub fn token_count(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.2}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

pub fn usd(v: f64) -> String {
    if v == 0.0 {
        "$0".to_string()
    } else if v < 0.01 {
        format!("${v:.4}")
    } else {
        format!("${v:.2}")
    }
}

pub fn device_kind_label(kind: &str) -> &'static str {
    match kind {
        "web" => "浏览器",
        "mobile" => "手机 App",
        "desktop" => "桌面端",
        "cli" => "命令行",
        _ => "设备",
    }
}