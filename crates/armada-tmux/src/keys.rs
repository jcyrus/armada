use crate::server::literal;

/// One thing typed, on its way to a pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyInput {
    /// Bytes exactly as the terminal sent them.
    Raw(Vec<u8>),
    /// A key by tmux's name for it.
    ///
    /// Arrows and their neighbours are sent this way because their bytes depend
    /// on a mode the *pane's* program has set, which only tmux knows.
    Named(&'static str),
    /// Pasted text, which the program may want to tell from typing.
    Paste(String),
}

/// One tmux invocation's worth of input.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Step {
    /// Arguments for `send-keys` commands, already joined with `;`.
    Keys(Vec<String>),
    Paste(String),
}

/// Group input into as few tmux invocations as keep its order.
pub(crate) fn steps(pane: &str, input: &[KeyInput]) -> Vec<Step> {
    let mut steps: Vec<Step> = Vec::new();
    for key in input {
        let command: Vec<String> = match key {
            KeyInput::Paste(text) => {
                steps.push(Step::Paste(text.clone()));
                continue;
            }
            KeyInput::Raw(bytes) if bytes.is_empty() => continue,
            KeyInput::Raw(bytes) => ["send-keys", "-t", pane, "-H"]
                .into_iter()
                .map(String::from)
                .chain(bytes.iter().map(|b| format!("{b:02x}")))
                .collect(),
            KeyInput::Named(name) => ["send-keys", "-t", pane]
                .into_iter()
                .map(String::from)
                .chain([literal(name)])
                .collect(),
        };
        match steps.last_mut() {
            Some(Step::Keys(args)) => {
                args.push(";".into());
                args.extend(command);
            }
            _ => steps.push(Step::Keys(command)),
        }
    }
    steps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_shares_an_invocation_and_a_paste_splits_it() {
        let got = steps(
            "%1",
            &[
                KeyInput::Raw(b"h;".to_vec()),
                KeyInput::Named("Up"),
                KeyInput::Raw(Vec::new()),
                KeyInput::Paste("x\ny".into()),
                KeyInput::Raw(vec![3]),
            ],
        );
        let keys = |s: &str| Step::Keys(s.split(' ').map(String::from).collect());
        assert_eq!(
            got,
            vec![
                keys("send-keys -t %1 -H 68 3b ; send-keys -t %1 Up"),
                Step::Paste("x\ny".into()),
                keys("send-keys -t %1 -H 03"),
            ]
        );
    }
}
