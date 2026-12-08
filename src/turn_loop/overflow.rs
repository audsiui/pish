//! Terminal copy for requests that do not fit the model window.

/// Terminal copy for a request this process already knows is too large: the
/// numbers are our own estimate, so they explain the failure.
pub(crate) fn local_overflow_message(window: usize, request: usize, attempts: u32) -> String {
    let compressed = if attempts == 0 {
        String::new()
    } else {
        format!("本轮已压缩 {attempts} 次仍未放下；")
    };
    format!(
        "上下文超出模型窗口（估算 {request} / 可用 {window} tokens）。{compressed}\
         请拆小本轮输入、换更大窗口的模型，或 /new 开新会话。"
    )
}

/// Terminal copy for a request the provider rejected. The pre-send estimate fit
/// the configured window, so the model's real window (or its tokeniser) is the
/// thing that disagrees; the provider's own words are the only real numbers.
pub(crate) fn provider_overflow_message(window: usize, attempts: u32, detail: &str) -> String {
    let compressed = if attempts == 0 {
        String::new()
    } else {
        format!("本轮已压缩 {attempts} 次仍未放下；")
    };
    let detail = detail.split_whitespace().collect::<Vec<_>>().join(" ");
    let detail: String = detail.chars().take(400).collect();
    format!(
        "上下文超出模型窗口（模型拒绝，配置可用 {window} tokens）。{compressed}\
         请确认 context_window/max_output_tokens 与模型实际窗口一致，或拆小本轮输入、/new 开新会话。\n模型返回：{detail}"
    )
}
