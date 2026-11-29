//! Which layer added each argument and environment variable of a command.

use std::collections::BTreeMap;

use stdg_core::{ArgValue, BindMode, Binding, CommandSpec};

/// One argument of the final command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Token {
    pub(crate) text: String,
    /// The layer whose `wrap`/`patch` wrote it: decides the nesting.
    pub(crate) level: usize,
    /// The layer it is for, e.g. a `--bind` Conty writes for the saves layer.
    pub(crate) origin: usize,
}

/// The command after each layer, with where every part came from.
#[derive(Debug, Default)]
pub(crate) struct Trace {
    pub(crate) argv: Vec<Token>,
    /// Every variable ever set, with its last value and origin.
    pub(crate) env: BTreeMap<String, (String, usize)>,
}

impl Trace {
    /// The runner's command, all from `origin`.
    pub(crate) fn new(spec: &CommandSpec, origin: usize) -> Self {
        let mut trace = Self {
            argv: argv(spec)
                .into_iter()
                .map(|text| Token {
                    text,
                    level: origin,
                    origin,
                })
                .collect(),
            env: BTreeMap::new(),
        };
        trace.record_env(spec, origin);
        trace
    }

    /// Records what layer `origin` changed to get `after`.
    pub(crate) fn step(&mut self, origin: usize, after: &CommandSpec, mounts: &[(usize, Binding)]) {
        let new = argv(after);
        let old: Vec<&str> = self.argv.iter().map(|t| t.text.as_str()).collect();
        // Wrapped whole: the old command sits inside the new one. Else keep the
        // common start and end, and the middle is new.
        let (start, end) = if let Some(at) = find(&new, &old) {
            (at, new.len() - at - old.len())
        } else {
            let start = new.iter().zip(&old).take_while(|(a, b)| a == *b).count();
            let end = new[start..]
                .iter()
                .rev()
                .zip(old[start..].iter().rev())
                .take_while(|(a, b)| a == *b)
                .count();
            (start, end)
        };
        let wrapped = find(&new, &old).is_some();
        let fresh = |text: &String| Token {
            text: text.clone(),
            level: origin,
            origin,
        };
        let old_tokens = std::mem::take(&mut self.argv);
        self.argv = if wrapped {
            new[..start]
                .iter()
                .map(fresh)
                .chain(old_tokens)
                .chain(new[new.len() - end..].iter().map(fresh))
                .collect()
        } else {
            old_tokens[..start]
                .iter()
                .cloned()
                .chain(new[start..new.len() - end].iter().map(fresh))
                .chain(old_tokens[old_tokens.len() - end..].iter().cloned())
                .collect()
        };
        self.refine(origin, mounts);
        self.record_env(after, origin);
    }

    fn record_env(&mut self, spec: &CommandSpec, origin: usize) {
        for (key, value) in &spec.env {
            let value = value.render();
            if self.env.get(key).is_none_or(|(v, _)| *v != value) {
                self.env.insert(key.clone(), (value, origin));
            }
        }
    }

    /// Credits groups `origin` wrote for others: `--setenv K` to whoever set
    /// `K`, a mount's flags to the layer that asked for the mount.
    fn refine(&mut self, origin: usize, mounts: &[(usize, Binding)]) {
        let groups = groups(&self.argv);
        for range in groups {
            let group = &self.argv[range.clone()];
            if group.iter().any(|t| t.level != origin) {
                continue;
            }
            let texts: Vec<&str> = group.iter().map(|t| t.text.as_str()).collect();
            let owner = match texts.as_slice() {
                ["--setenv" | "--unsetenv", key, ..] => {
                    self.env.get(*key).map(|(_, o)| *o).filter(|o| *o != origin)
                }
                // The working dir is the wrapper's own, even inside a mount.
                ["--chdir", ..] => None,
                [flag, values @ ..] if flag.starts_with('-') => mounts
                    .iter()
                    .find(|(_, b)| values.iter().any(|v| mount_paths(b).contains(v)))
                    .map(|(o, _)| *o),
                _ => None,
            };
            if let Some(owner) = owner {
                for token in &mut self.argv[range] {
                    token.origin = owner;
                }
            }
        }
    }
}

/// Program then args, rendered.
pub(crate) fn argv(spec: &CommandSpec) -> Vec<String> {
    spec.program
        .iter()
        .map(|p| p.effective().display().to_string())
        .chain(spec.args.iter().map(ArgValue::render))
        .collect()
}

fn mount_paths(binding: &Binding) -> Vec<&str> {
    let mut paths = vec![binding.source.host(), binding.source.effective()];
    if let BindMode::Overlay { upper, work } = &binding.mode {
        paths.extend([upper.as_path(), work.as_path()]);
    }
    paths.into_iter().filter_map(|p| p.to_str()).collect()
}

/// Ranges of `tokens` read as one option: a `-flag` and the values after it;
/// `--` takes the program after it. Never spans two levels.
pub(crate) fn groups(tokens: &[Token]) -> Vec<std::ops::Range<usize>> {
    let mut out: Vec<std::ops::Range<usize>> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        let continues = out.last().is_some_and(|last| {
            let head = &tokens[last.start].text;
            tokens[last.start].level == token.level
                && !token.text.starts_with('-')
                && (head != "--" || last.len() == 1)
        });
        match out.last_mut() {
            Some(last) if continues => last.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

fn find(haystack: &[String], needle: &[&str]) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&i| {
        haystack[i..i + needle.len()]
            .iter()
            .zip(needle)
            .all(|(a, b)| a == b)
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use stdg_core::{BindPurpose, PathValue};

    use super::*;

    fn spec(argv: &[&str]) -> CommandSpec {
        let mut spec = CommandSpec::new(PathValue::Host(PathBuf::from(argv[0])));
        for arg in &argv[1..] {
            spec.push_arg_literal((*arg).to_string());
        }
        spec
    }

    fn levels(trace: &Trace) -> Vec<(&str, usize, usize)> {
        trace
            .argv
            .iter()
            .map(|t| (t.text.as_str(), t.level, t.origin))
            .collect()
    }

    #[test]
    fn wraps_and_patches_are_credited_to_their_layer() {
        let mut game = spec(&["/g/game.exe", "-fs"]);
        game.set_env_literal("A", "1");
        let mut trace = Trace::new(&game, 0);

        // A patch appends an arg and sets a variable.
        let mut patched = spec(&["/g/game.exe", "-fs", "-x"]);
        patched.set_env_literal("A", "1");
        patched.set_env_literal("B", "2");
        trace.step(1, &patched, &[]);

        // A wrapper puts the command inside its own.
        let mut wrapped = spec(&["/p/proton", "run", "/g/game.exe", "-fs", "-x"]);
        wrapped.set_env_literal("C", "3");
        trace.step(2, &wrapped, &[]);

        assert_eq!(
            levels(&trace),
            vec![
                ("/p/proton", 2, 2),
                ("run", 2, 2),
                ("/g/game.exe", 0, 0),
                ("-fs", 0, 0),
                ("-x", 1, 1),
            ]
        );
        assert_eq!(trace.env["A"], ("1".to_string(), 0));
        assert_eq!(trace.env["B"], ("2".to_string(), 1));
        assert_eq!(trace.env["C"], ("3".to_string(), 2));
    }

    #[test]
    fn sandbox_args_go_to_the_layer_they_are_for() {
        let mut inner = spec(&["/p/proton", "run"]);
        inner.set_env_literal("WINEPREFIX", "/pfx");
        let mut trace = Trace::new(&inner, 1);
        let mount = Binding {
            source: PathValue::Host(PathBuf::from("/saves/x")),
            mode: BindMode::ReadWrite,
            purpose: BindPurpose("saves".to_string()),
        };
        let outer = spec(&[
            "/bin/conty",
            "--bind",
            "/saves/x",
            "/saves/x",
            "--setenv",
            "WINEPREFIX",
            "/pfx",
            "--bind",
            "/goinfre",
            "/goinfre",
            "--",
            "/p/proton",
            "run",
        ]);
        trace.step(3, &outer, &[(2, mount)]);
        let origin_of = |i: usize| trace.argv[i].origin;
        assert_eq!(origin_of(1), 2, "mount asked by the saves layer");
        assert_eq!(origin_of(4), 1, "variable set by proton");
        assert_eq!(origin_of(7), 3, "conty's own mount");
        assert!(trace.argv[..11].iter().all(|t| t.level == 3));
    }

    #[test]
    fn options_are_grouped_with_their_values() {
        let tokens: Vec<Token> = ["/bin/x", "--a", "1", "2", "-b", "--", "/inner", "-c", "v"]
            .iter()
            .enumerate()
            .map(|(i, t)| Token {
                text: (*t).to_string(),
                level: usize::from(i >= 6),
                origin: 0,
            })
            .collect();
        assert_eq!(groups(&tokens), vec![0..1, 1..4, 4..5, 5..6, 6..7, 7..9]);
        let same: Vec<Token> = ["--", "/p", "x", "-c"]
            .iter()
            .map(|t| Token {
                text: (*t).to_string(),
                level: 0,
                origin: 0,
            })
            .collect();
        assert_eq!(groups(&same), vec![0..2, 2..3, 3..4]);
    }
}
