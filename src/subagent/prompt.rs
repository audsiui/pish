/// The message a child receives: the goal, prefixed by context when the parent
/// supplied any.
pub(crate) fn task_message(goal: &str, context: Option<&str>) -> String {
    match context.map(str::trim).filter(|value| !value.is_empty()) {
        Some(context) => format!("CONTEXT:\n{context}\n\nTASK:\n{goal}"),
        None => goal.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::task_message;

    #[test]
    fn context_wraps_the_goal_once() {
        assert_eq!(task_message("do it", None), "do it");
        assert_eq!(task_message("do it", Some("   ")), "do it");
        assert_eq!(
            task_message("do it", Some(" repo x ")),
            "CONTEXT:\nrepo x\n\nTASK:\ndo it"
        );
    }
}
