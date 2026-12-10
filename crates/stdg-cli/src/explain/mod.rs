//! `stdgames explain --game <id> --mode <mode>`

mod trace;

use std::collections::BTreeMap;

use anyhow::Context as _;
use stdg_core::{
    BindMode, Binding, CommandSpec, LaunchCtx, LayerCatalog, Plan, RunKind, RunnerCatalog,
    SessionId, SessionInfo,
};

use crate::settings;
use crate::style::{ColorChoice, Style, pad};
use trace::{Trace, groups};

/// What `explain` prints.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Options {
    /// Layer params, mount details, variable values, settings writes.
    pub(crate) verbose: bool,
    /// The exact command on one line instead of the tree.
    pub(crate) linear: bool,
    /// Keep `$HOME` instead of `~`.
    pub(crate) full_paths: bool,
    pub(crate) color: ColorChoice,
}

/// The plan, applied layer by layer without running anything.
struct Explained {
    plan: Plan,
    /// Index 0 is the game (the runner's command), then layers inside out.
    origins: Vec<String>,
    trace: Trace,
    spec: CommandSpec,
    mounts: Vec<(usize, Binding)>,
    ctx: LaunchCtx,
    notes: Vec<String>,
}

pub(crate) fn run(
    game_id_str: &str,
    mode_id_str: &str,
    profile: Option<String>,
    source: stdg_launcher::plan::Source,
    options: Options,
) -> anyhow::Result<()> {
    let (registry, plan) =
        stdg_launcher::plan::load_plan_from(game_id_str, mode_id_str, profile, source)?;
    let runner = registry
        .resolve_runner(&plan.runner)
        .with_context(|| format!("runner `{}` not found in the registry", plan.runner))?;

    let mut ctx = LaunchCtx {
        plan: plan.clone(),
        session: SessionInfo {
            id: SessionId("explain".to_string()),
            tmp_dir: std::env::temp_dir().join("stdgames-explain"),
        },
        bindings: Vec::new(),
        run_kind: RunKind::DryRun,
        wine_prefix: None,
    };

    let mut spec: CommandSpec = runner.build(&ctx)?;
    let mut trace = Trace::new(&spec, 0);
    let mut origins = vec!["game".to_string()];
    let mut mounts: Vec<(usize, Binding)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();

    for (slot, layer_ref) in plan.layers_inside_out() {
        let origin = origins.len();
        origins.push(layer_ref.id.to_string());
        let layer = match registry.resolve_layer(layer_ref, &plan.config) {
            Ok(layer) => layer,
            Err(e) => {
                notes.push(format!(
                    "{slot:?}/{}: could not resolve layer: {e}",
                    layer_ref.id
                ));
                continue;
            }
        };
        if let Err(d) = layer.preflight(&ctx) {
            notes.push(format!(
                "{slot:?}/{}: preflight {:?}: {}",
                layer_ref.id, d.severity, d.message
            ));
        }
        if let Some(prefix) = layer.wine_prefix() {
            ctx.wine_prefix = Some(prefix);
        }
        let needs = layer.container_needs(&ctx);
        mounts.extend(needs.iter().cloned().map(|b| (origin, b)));
        ctx.bindings.extend(needs);

        let mut patched = spec.clone();
        match layer.patch(&mut patched, &ctx) {
            Ok(()) => {
                spec = patched;
                trace.step(origin, &spec, &mounts);
            }
            Err(e) => notes.push(format!("{slot:?}/{}: patch() failed: {e}", layer_ref.id)),
        }
        match layer.wrap(spec.clone(), &ctx) {
            Ok(outcome) => {
                spec = outcome.into_command();
                trace.step(origin, &spec, &mounts);
            }
            Err(e) => notes.push(format!("{slot:?}/{}: wrap() failed: {e}", layer_ref.id)),
        }
    }

    let explained = Explained {
        plan,
        origins,
        trace,
        spec,
        mounts,
        ctx,
        notes,
    };
    Printer::new(options).print(explained);
    Ok(())
}

struct Printer {
    options: Options,
    style: Style,
    home: Option<String>,
}

#[expect(clippy::print_stdout, reason = "user-facing CLI output")]
impl Printer {
    fn new(options: Options) -> Self {
        Self {
            options,
            style: Style::new(options.color),
            home: std::env::var("HOME").ok().filter(|h| h.len() > 1),
        }
    }

    fn print(&self, mut e: Explained) {
        self.header(&e.plan);
        self.layers(&e);
        if self.options.linear {
            self.linear(&e.spec);
        } else {
            self.tree(&e);
        }
        self.mounts(&e);
        self.env(&e);
        match settings::resolve(&e.plan, &e.ctx.bindings, e.ctx.wine_prefix.clone(), None) {
            Ok(Some((name, writes))) => {
                println!(
                    "{}  {}",
                    self.style.heading("Settings"),
                    self.style.bold(&name)
                );
                if self.options.verbose {
                    settings::print_writes(&writes);
                } else {
                    for w in &writes {
                        println!("  {}", self.path(&w.file.guest.display().to_string()));
                    }
                }
                println!();
            }
            Ok(None) => {}
            Err(err) => e.notes.push(format!("settings: {err}")),
        }
        if !e.notes.is_empty() {
            println!("{}", self.style.heading("Problems"));
            for note in &e.notes {
                println!("  {} {}", self.style.warn("!"), note);
            }
        }
    }

    fn header(&self, plan: &Plan) {
        let s = self.style;
        println!(
            "{} {} {}",
            s.bold(&plan.game_id.to_string()),
            s.dim("·"),
            s.bold(&plan.mode_id.to_string())
        );
        let mut facts = vec![
            format!("target {:?}", plan.target),
            format!("runner {}", plan.runner),
        ];
        if !plan.config.needs.is_empty() {
            facts.push(format!("needs {}", plan.config.needs.join(", ")));
        }
        if plan.config.client.is_some() {
            facts.push("client".to_string());
        }
        println!("  {}", s.dim(&facts.join(" · ")));
        println!();
    }

    fn layers(&self, e: &Explained) {
        let s = self.style;
        println!("{}  {}", s.heading("Layers"), s.dim("inside out"));
        for (i, (slot, layer_ref)) in e.plan.layers_inside_out().enumerate() {
            println!(
                "  {} {}",
                pad(&s.dim(&format!("{slot:?}")), 12),
                s.layer_bold(i + 1, &layer_ref.id.to_string())
            );
            if self.options.verbose {
                for (k, v) in &layer_ref.params {
                    println!("               {} = {}", s.dim(k), self.path(v));
                }
            }
        }
        println!();
    }

    /// One option per line, nested by wrapper, colored by layer.
    fn tree(&self, e: &Explained) {
        let s = self.style;
        println!(
            "{}  {}",
            s.heading("Command"),
            s.dim("outermost first · --linear for one line")
        );
        let argv = &e.trace.argv;
        // Outer wrappers were applied last: higher index, less indent.
        let mut levels: Vec<usize> = argv.iter().map(|t| t.level).collect();
        levels.sort_unstable();
        levels.dedup();
        let depth = |level: usize| levels.iter().filter(|l| **l > level).count();
        let label_width = levels
            .iter()
            .map(|l| e.origins[*l].len())
            .max()
            .unwrap_or(0)
            + 2;

        // Bare flags (no values) share a line with the program or flags before them.
        let mut lines: Vec<std::ops::Range<usize>> = Vec::new();
        for range in groups(argv) {
            let bare = |r: &std::ops::Range<usize>| {
                r.len() == 1 && (argv[r.start].text.starts_with('-') || r.start == 0)
            };
            let joins = lines.last().is_some_and(|line| {
                bare(&range)
                    && argv[range.start].text != "--"
                    && argv[line.start].level == argv[range.start].level
                    && argv[line.start].origin == argv[range.start].origin
                    && (line.start..line.end)
                        .all(|i| argv[i].text.starts_with('-') || i == line.start)
                    && groups(&argv[line.clone()]).iter().all(|g| g.len() == 1)
            });
            match lines.last_mut() {
                Some(line) if joins => line.end = range.end,
                _ => lines.push(range),
            }
        }

        let mut last_level = None;
        for range in lines {
            let group = &argv[range];
            let first = &group[0];
            let label = if last_level == Some(first.level) {
                String::new()
            } else {
                s.layer_bold(first.level, &e.origins[first.level])
            };
            last_level = Some(first.level);
            let words: Vec<String> = group
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let text = self.path(&shell_quote(&t.text));
                    // A mount onto the same path: `--bind /x =`.
                    if i > 1 && t.text == group[i - 1].text && t.text.starts_with('/') {
                        s.dim("=")
                    } else if t.text.starts_with('-') || (i == 0 && t.level == 0) {
                        s.layer_bold(t.origin, &text)
                    } else if t.origin == first.level {
                        text
                    } else {
                        s.layer(t.origin, &text)
                    }
                })
                .collect();
            let credit = if first.origin == first.level {
                String::new()
            } else {
                format!(
                    "  {}",
                    s.layer(first.origin, &format!("◂ {}", e.origins[first.origin]))
                )
            };
            println!(
                "  {}{}{}{credit}",
                pad(&label, label_width),
                "  ".repeat(depth(first.level)),
                words.join(" ")
            );
        }
        if let Some(cwd) = &e.spec.cwd {
            println!(
                "  {} {}",
                pad(&s.dim("cwd"), label_width),
                self.path(&cwd.effective().display().to_string())
            );
        }
        println!();
    }

    /// The exact command, shell-quoted, ready to paste.
    fn linear(&self, spec: &CommandSpec) {
        println!("{}", self.style.heading("Command"));
        let env = spec
            .env
            .iter()
            .map(|(k, v)| format!("{k}={}", shell_quote(&v.render())));
        let args = trace::argv(spec).into_iter().map(|a| shell_quote(&a));
        println!("{}", env.chain(args).collect::<Vec<_>>().join(" "));
        println!();
    }

    fn mounts(&self, e: &Explained) {
        if e.mounts.is_empty() {
            return;
        }
        let s = self.style;
        println!("{}", s.heading("Mounts"));
        let rows: Vec<(String, String, usize)> = e
            .mounts
            .iter()
            .map(|(origin, b)| {
                let mode = match b.mode {
                    BindMode::ReadOnly => "ro",
                    BindMode::ReadWrite => "rw",
                    BindMode::OverlayLower => "lower",
                    BindMode::Overlay { .. } => "overlay",
                };
                (
                    mode.to_string(),
                    self.path(&b.source.host().display().to_string()),
                    *origin,
                )
            })
            .collect();
        let width = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0) + 2;
        for ((mode, host, origin), (_, b)) in rows.iter().zip(&e.mounts) {
            println!(
                "  {} {} {}",
                pad(&s.dim(mode), 8),
                pad(host, width),
                s.layer(*origin, &e.origins[*origin])
            );
            if self.options.verbose {
                let guest = b.source.effective();
                if guest != b.source.host() {
                    println!(
                        "           {} {}",
                        s.dim("at"),
                        self.path(&guest.display().to_string())
                    );
                }
                if let BindMode::Overlay { upper, .. } = &b.mode {
                    println!(
                        "           {} {}",
                        s.dim("writes to"),
                        self.path(&upper.display().to_string())
                    );
                }
                println!("           {} {}", s.dim("for"), b.purpose.0);
            }
        }
        println!();
    }

    fn env(&self, e: &Explained) {
        if e.trace.env.is_empty() {
            return;
        }
        let s = self.style;
        if self.options.verbose {
            println!("{}", s.heading("Environment"));
        } else {
            println!("{}  {}", s.heading("Environment"), s.dim("-v for values"));
        }
        let width = e
            .trace
            .env
            .values()
            .map(|(_, o)| e.origins[*o].len())
            .max()
            .unwrap_or(0)
            + 2;
        let mut by_origin: BTreeMap<usize, Vec<(&str, &str)>> = BTreeMap::new();
        for (key, (value, origin)) in &e.trace.env {
            by_origin.entry(*origin).or_default().push((key, value));
        }
        for (origin, vars) in by_origin {
            let label = pad(&s.layer(origin, &e.origins[origin]), width);
            if self.options.verbose {
                for (i, (key, value)) in vars.iter().enumerate() {
                    let label = if i == 0 {
                        label.clone()
                    } else {
                        " ".repeat(width)
                    };
                    println!("  {label}{}={}", s.bold(key), self.path(value));
                }
            } else {
                let keys: Vec<&str> = vars.iter().map(|(k, _)| *k).collect();
                println!("  {label}{}", keys.join(" "));
            }
        }
        println!();
    }

    /// `$HOME` shown as `~`, unless `--full-paths`.
    fn path(&self, text: &str) -> String {
        match &self.home {
            Some(home) if !self.options.full_paths => {
                if text == home {
                    "~".to_string()
                } else {
                    text.replace(&format!("{home}/"), "~/")
                }
            }
            _ => text.to_string(),
        }
    }
}

/// Single-quoted unless every char is safe in a shell word.
fn shell_quote(text: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "_@%+=:,./-".contains(c);
    if !text.is_empty() && text.chars().all(safe) {
        text.to_string()
    } else {
        format!("'{}'", text.replace('\'', r"'\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_quote_leaves_plain_words() {
        assert_eq!(shell_quote("/usr/bin/x"), "/usr/bin/x");
        assert_eq!(shell_quote("--uid=1"), "--uid=1");
        assert_eq!(shell_quote(""), "''");
        assert_eq!(shell_quote(r#""$@"; echo"#), r#"'"$@"; echo'"#);
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }
}
