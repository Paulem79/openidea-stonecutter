//! Stonecutter Dev for OpenIDEA.
//!
//! Recreation of the Stonecutter Dev IntelliJ plugin (`stonecutter/intellij-plugin`)
//! for OpenIDEA, providing:
//! - Stitcher in-comment language support (`//?`, `//$`, `//~`, `/*?*/`, `#?`, `--?`, `<!--?-->`)
//! - Semantic syntax highlighting, diagnostics, completion, hover, inlay hints, folding, highlights, rename, quick fixes
//! - Stonecutter Gradle configuration discovery (`settings.gradle[.kts]`, `stonecutter.gradle[.kts]`, `build.gradle[.kts]`, `versions/*/gradle.properties`)
//! - Status bar active version dropdown, sidebar tool window, Run Anything (`stonecutter` / `sc`), and Before-Commit VCS version check

pub mod editor;
pub mod project;
pub mod stitcher;
pub mod version;

use std::collections::HashMap;

use openidea_plugin::commit::{CommitChecks, CommitProblem};
use openidea_plugin::diagnostics::DiagnosticsProvider;
use openidea_plugin::execution::{RunAnything, RunAnythingItem};
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::inlay_hints::{InlayHint, InlayHints};
use openidea_plugin::language_features::{FoldRange, GutterAction, Highlight, LanguageFeatures};
use openidea_plugin::providers::{
    CodeAction, CompletionItem, Document, LineMarker, PrepareRename, Providers, RenameProvider,
};
use openidea_plugin::semantic_tokens::{SemanticToken, SemanticTokens};
use openidea_plugin::views::{Body, Button, TreeItem, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    CommitDraft, Context, Diagnostic, Error, Event, EventKind, Invocation, Location, NotificationLevel, PickItem,
    Plugin, Position, Project, Range, StatusItem, StatusMenuEntry, TextEdit, host, register_plugin,
};

use crate::project::StonecutterProject;

const STATUS_ITEM_ID: &str = "stonecutter-version";
const VIEW_ID: &str = "stonecutter-panel";
const STORAGE_COMMIT_CHECK_KEY: &str = "commit_check_enabled";

#[derive(Default)]
pub struct StonecutterPlugin {
    /// Cached Stonecutter metadata keyed by project root path.
    projects: HashMap<String, StonecutterProject>,
}

impl StonecutterPlugin {
    fn get_or_discover(&mut self, project: &Project) -> StonecutterProject {
        let Ok(root) = project.root() else {
            return StonecutterProject::default();
        };
        if let Some(cached) = self.projects.get(&root) {
            return cached.clone();
        }
        let discovered = StonecutterProject::discover(project);
        self.projects.insert(root, discovered.clone());
        discovered
    }

    fn refresh_project(&mut self, project: &Project) -> StonecutterProject {
        let discovered = StonecutterProject::discover(project);
        if let Ok(root) = project.root() {
            self.projects.insert(root, discovered.clone());
        }
        self.update_status_bar(&discovered, true);
        let _ = host::refresh_view(VIEW_ID);
        discovered
    }

    fn project_for_path(&mut self, path: &str) -> Option<StonecutterProject> {
        let normalized = path.replace('\\', "/");
        // Check cache first (longest matching root wins)
        let mut best_match: Option<(&str, &StonecutterProject)> = None;
        for (root, sc) in &self.projects {
            let norm_root = root.replace('\\', "/");
            if normalized.starts_with(&norm_root) {
                if best_match.is_none_or(|(r, _)| norm_root.len() > r.len()) {
                    best_match = Some((root.as_str(), sc));
                }
            }
        }
        if let Some((_, sc)) = best_match {
            return Some(sc.clone());
        }

        // Lazy discovery from host projects
        if let Some(proj) = host::project_of(path) {
            let sc = self.get_or_discover(&proj);
            return Some(sc);
        }
        if let Ok(all) = host::projects() {
            if let Some(proj) = all.first() {
                let sc = self.get_or_discover(proj);
                return Some(sc);
            }
        }
        None
    }

    fn update_status_bar(&self, sc: &StonecutterProject, per_window: bool) {
        if !sc.is_stonecutter {
            if per_window {
                let _ = host::remove_window_status_item(STATUS_ITEM_ID);
            } else {
                host::remove_status_item(STATUS_ITEM_ID);
            }
            return;
        }

        let active = sc.active.as_deref().unwrap_or("none");
        let text = match sc.vcs.as_deref() {
            Some(vcs) if vcs != active => format!("SC: {active} (vcs: {vcs})"),
            _ => format!("SC: {active}"),
        };
        let tooltip = match sc.vcs.as_deref() {
            Some(vcs) => format!("Stonecutter Active Version: {active} (VCS: {vcs})\nClick to switch version"),
            None => format!("Stonecutter Active Version: {active}\nClick to switch version"),
        };

        let item = StatusItem {
            text,
            tooltip: Some(tooltip),
            command: Some("switch-version".into()),
        };

        let mut menu = Vec::new();
        menu.push(StatusMenuEntry::Header("Stonecutter Versions".into()));
        for node in &sc.versions {
            let mut tags = Vec::new();
            if sc.active.as_deref() == Some(node.project.as_str()) {
                tags.push("active");
            }
            if sc.vcs.as_deref() == Some(node.project.as_str()) {
                tags.push("vcs");
            }
            let desc = if tags.is_empty() {
                if node.version != node.project {
                    Some(node.version.clone())
                } else {
                    None
                }
            } else {
                Some(tags.join(", "))
            };
            let mut entry = StatusMenuEntry::action(&node.project, "switch-to").with_argument(&node.project);
            if let Some(d) = desc {
                entry = entry.with_description(d);
            }
            menu.push(entry);
        }

        if sc.vcs.is_some() {
            menu.push(StatusMenuEntry::Separator);
            menu.push(StatusMenuEntry::action("Reset Active Version to VCS", "reset-version"));
        }
        menu.push(StatusMenuEntry::Separator);
        menu.push(StatusMenuEntry::action("Run Chiseled Build", "chiseled-build"));
        menu.push(StatusMenuEntry::action("Refresh Stonecutter Config", "refresh"));

        let res = if per_window {
            host::set_window_status_item_menu(STATUS_ITEM_ID, &item, &menu)
        } else {
            host::set_status_item_menu(STATUS_ITEM_ID, &item, &menu)
        };
        if res.is_err() {
            host::set_status_item(STATUS_ITEM_ID, &item);
        }
    }

    fn run_gradle_task(&mut self, project: &Project, task_title: &str, args: &[String]) -> Result<Option<String>, Error> {
        let task = host::begin_task(task_title, true);
        task.report(0, None, Some(&format!("Running Gradle: {}", args.join(" "))));

        // Prefer project wrapper (`gradlew`), fallback to `gradle`
        let res = project
            .run_process("gradlew", args, None)
            .or_else(|err| match err {
                Error::Denied(_) | Error::NotFound(_) => project.run_process("gradle", args, None),
                other => Err(other),
            });

        match res {
            Ok(out) => {
                if task.is_cancelled() {
                    return Err(Error::Cancelled);
                }
                if out.status == Some(0) {
                    self.refresh_project(project);
                    host::notify(NotificationLevel::Info, "Stonecutter", &format!("{task_title} completed."));
                    Ok(None)
                } else {
                    let detail = if !out.stderr.trim().is_empty() {
                        out.stderr.trim().lines().last().unwrap_or("Gradle failed").to_string()
                    } else {
                        format!("Gradle exited with status {:?}", out.status)
                    };
                    host::notify(NotificationLevel::Error, "Stonecutter", &detail);
                    Err(Error::Failed(detail))
                }
            }
            Err(Error::Denied(_)) => {
                let cmd_line = format!("./gradlew {}", quote_args(args));
                let _ = host::copy_to_clipboard(&cmd_line);
                host::notify(
                    NotificationLevel::Warning,
                    "Stonecutter",
                    &format!("Gradle execution permission not granted. Run manually (copied): {cmd_line}"),
                );
                Ok(Some(format!("Run in terminal: {cmd_line}")))
            }
            Err(e) => Err(e),
        }
    }

    fn switch_to_version(&mut self, project: &Project, target: &str) -> Result<Option<String>, Error> {
        let task_name = format!("Set active project to {target}");
        self.run_gradle_task(project, &format!("Stonecutter: Switch to {target}"), &[task_name])
    }

    fn switch_adjacent(&mut self, project: &Project, delta: isize) -> Result<Option<String>, Error> {
        let sc = self.get_or_discover(project);
        if sc.versions.is_empty() {
            return Err(Error::Failed("No Stonecutter versions found in this project".into()));
        }
        let cur_idx = sc
            .active
            .as_deref()
            .and_then(|a| sc.versions.iter().position(|v| v.project == a))
            .unwrap_or(0) as isize;
        let next_idx = cur_idx + delta;
        if next_idx < 0 || next_idx >= sc.versions.len() as isize {
            return Ok(Some(format!(
                "Already at the {} Stonecutter version ({})",
                if delta > 0 { "latest" } else { "earliest" },
                sc.versions[cur_idx as usize].project
            )));
        }
        let target = sc.versions[next_idx as usize].project.clone();
        self.switch_to_version(project, &target)
    }

    fn commit_check_enabled(&self) -> bool {
        match host::storage::get(STORAGE_COMMIT_CHECK_KEY) {
            Ok(Some(v)) => v != "false",
            _ => true,
        }
    }
}

fn quote_args(args: &[String]) -> String {
    args.iter()
        .map(|a| {
            if a.contains(' ') {
                format!("\"{a}\"")
            } else {
                a.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl Plugin for StonecutterPlugin {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::FilesChanged);
        let _ = host::subscribe(EventKind::EditorFocused);
        if let Ok(projects) = host::projects() {
            if let Some(proj) = projects.first() {
                let sc = self.get_or_discover(proj);
                self.update_status_bar(&sc, false);
            }
        }
        Ok(())
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        let mut should_refresh = false;
        let mut should_update_bar = false;

        for ev in events {
            match ev {
                Event::FileSaved(path) => {
                    if is_gradle_or_props(path) {
                        should_refresh = true;
                    }
                }
                Event::FilesChanged(changed) => {
                    if changed
                        .created
                        .iter()
                        .chain(changed.modified.iter())
                        .chain(changed.removed.iter())
                        .any(|p| is_gradle_or_props(p))
                    {
                        should_refresh = true;
                    }
                }
                Event::EditorFocused(_) | Event::FileOpened(_) => {
                    should_update_bar = true;
                }
                _ => {}
            }
        }

        if let Some(project) = ctx.project() {
            if should_refresh {
                self.refresh_project(&project);
            } else if should_update_bar {
                let sc = self.get_or_discover(&project);
                self.update_status_bar(&sc, true);
            }
        }
    }

    fn run_command(&mut self, id: &str, ctx: &Invocation, arg: Option<&str>) -> Result<Option<String>, Error> {
        match id {
            "refresh" => {
                let project = ctx.project().ok_or("No project is open")?;
                let sc = self.refresh_project(&project);
                if sc.is_stonecutter {
                    let active = sc.active.as_deref().unwrap_or("none");
                    Ok(Some(format!(
                        "Stonecutter refreshed: {} version(s), active = {active}",
                        sc.versions.len()
                    )))
                } else {
                    Ok(Some("No Stonecutter configuration found in this project.".into()))
                }
            }
            "switch-version" => {
                let project = ctx.project().ok_or("No project is open")?;
                let sc = self.get_or_discover(&project);
                if !sc.is_stonecutter || sc.versions.is_empty() {
                    return Err("No Stonecutter versions found in this project".into());
                }
                let items: Vec<PickItem> = sc
                    .versions
                    .iter()
                    .map(|v| {
                        let mut tags = Vec::new();
                        if sc.active.as_deref() == Some(v.project.as_str()) {
                            tags.push("active");
                        }
                        if sc.vcs.as_deref() == Some(v.project.as_str()) {
                            tags.push("vcs");
                        }
                        PickItem {
                            key: v.project.clone(),
                            label: v.project.clone(),
                            description: if tags.is_empty() {
                                Some(v.version.clone())
                            } else {
                                Some(format!("{} [{}]", v.version, tags.join(", ")))
                            },
                        }
                    })
                    .collect();
                let Some(chosen) = host::pick("Switch Stonecutter Active Version", &items)? else {
                    return Err(Error::Cancelled);
                };
                self.switch_to_version(&project, &chosen)
            }
            "switch-to" => {
                let project = ctx.project().ok_or("No project is open")?;
                let target = arg.ok_or("Missing target version")?;
                self.switch_to_version(&project, target)
            }
            "next-version" => {
                let project = ctx.project().ok_or("No project is open")?;
                self.switch_adjacent(&project, 1)
            }
            "prev-version" => {
                let project = ctx.project().ok_or("No project is open")?;
                self.switch_adjacent(&project, -1)
            }
            "reset-version" => {
                let project = ctx.project().ok_or("No project is open")?;
                self.run_gradle_task(
                    &project,
                    "Stonecutter: Reset Active Project",
                    &["Reset active project".into()],
                )
            }
            "chiseled-build" => {
                let project = ctx.project().ok_or("No project is open")?;
                self.run_gradle_task(&project, "Stonecutter: Chiseled Build", &["chiseledBuild".into()])
            }
            "evaluate-expression" => {
                let project = ctx.project().ok_or("No project is open")?;
                let sc = self.get_or_discover(&project);
                let Some(raw) = host::input("Stitcher condition expression (e.g. >=1.21 && fabric)", Some(">=1.21"))?
                else {
                    return Err(Error::Cancelled);
                };
                let fake_doc = format!("//? {raw}");
                let comments = stitcher::scan_document(&fake_doc, "java");
                let Some(comment) = comments.first() else {
                    return Err("Invalid Stitcher expression".into());
                };
                if let Some(err) = comment.errors.first() {
                    return Err(format!("Syntax error: {}", err.message).into());
                }
                let analysis = stitcher::analyze_document(&comments, Some(&sc));
                if let Some(cov) = analysis.coverage.first() {
                    let msg = if cov.taken.is_empty() {
                        format!("`{raw}` matches NO versions")
                    } else {
                        format!("`{raw}` matches: {}", cov.taken.join(", "))
                    };
                    host::notify(NotificationLevel::Info, "Stonecutter Expression", &msg);
                    Ok(Some(msg))
                } else {
                    Ok(Some("No configured Stonecutter versions to evaluate against.".into()))
                }
            }
            "toggle-commit-check" => {
                let next = !self.commit_check_enabled();
                let _ = host::storage::set(STORAGE_COMMIT_CHECK_KEY, if next { "true" } else { "false" });
                let state = if next { "enabled" } else { "disabled" };
                host::notify(
                    NotificationLevel::Info,
                    "Stonecutter",
                    &format!("Active version before-commit check {state}."),
                );
                Ok(Some(format!("Commit check {state}")))
            }
            _ => Err(Error::NotFound(format!("unknown command {id}"))),
        }
    }
}

impl Providers for StonecutterPlugin {
    fn completion(&mut self, doc: &Document, at: Position, _trigger: Option<&str>) -> Vec<CompletionItem> {
        let sc = self.project_for_path(&doc.path);
        editor::completion(doc, at, sc.as_ref())
    }

    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        let sc = self.project_for_path(&doc.path);
        editor::code_actions(doc, selection, sc.as_ref())
    }

    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        let sc = self.project_for_path(&doc.path);
        editor::definition(doc, at, sc.as_ref())
    }

    fn line_markers(&mut self, doc: &Document) -> Vec<LineMarker> {
        let sc = self.project_for_path(&doc.path);
        editor::line_markers(doc, sc.as_ref())
    }
}

impl SemanticTokens for StonecutterPlugin {
    fn semantic_tokens(&mut self, doc: &Document) -> Vec<SemanticToken> {
        editor::semantic_tokens(doc)
    }
}

impl DiagnosticsProvider for StonecutterPlugin {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        let sc = self.project_for_path(&doc.path);
        editor::diagnostics(doc, sc.as_ref())
    }
}

impl HoverProvider for StonecutterPlugin {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        let sc = self.project_for_path(&doc.path);
        editor::hover(doc, at, sc.as_ref())
    }
}

impl InlayHints for StonecutterPlugin {
    fn inlay_hints(&mut self, doc: &Document, range: Range) -> Vec<InlayHint> {
        let sc = self.project_for_path(&doc.path);
        editor::inlay_hints(doc, range, sc.as_ref())
    }
}

impl LanguageFeatures for StonecutterPlugin {
    fn folding(&mut self, doc: &Document) -> Vec<FoldRange> {
        editor::folding(doc)
    }

    fn document_highlights(&mut self, doc: &Document, at: Position) -> Vec<Highlight> {
        editor::document_highlights(doc, at)
    }

    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        let sc = self.project_for_path(&doc.path);
        editor::gutter_actions(doc, sc.as_ref())
    }
}

impl RenameProvider for StonecutterPlugin {
    fn prepare_rename(&mut self, doc: &Document, at: Position) -> Option<PrepareRename> {
        editor::prepare_rename(doc, at)
    }

    fn rename(&mut self, doc: &Document, at: Position, new_name: &str) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
        editor::rename(doc, at, new_name)
    }
}

impl Views for StonecutterPlugin {
    fn render(&mut self, _view: &str, _viewport: Option<Viewport>, ctx: &Invocation) -> Result<View, Error> {
        let Some(project) = ctx.project() else {
            return Ok(View::message("Open a project to inspect Stonecutter configuration."));
        };
        let sc = self.get_or_discover(&project);
        if !sc.is_stonecutter {
            return Ok(View::message(
                "No Stonecutter project detected.\nAdd `dev.kikugie.stonecutter` to `settings.gradle[.kts]` or create `stonecutter.gradle[.kts]`.",
            ));
        }

        let mut items = Vec::new();

        // Versions group
        items.push(
            TreeItem::new("group:versions", &format!("Versions ({})", sc.versions.len()))
                .icon("folder")
                .expandable(true),
        );
        for v in &sc.versions {
            let mut tags = Vec::new();
            if sc.active.as_deref() == Some(v.project.as_str()) {
                tags.push("active");
            }
            if sc.vcs.as_deref() == Some(v.project.as_str()) {
                tags.push("vcs");
            }
            let detail = if tags.is_empty() {
                v.version.clone()
            } else {
                format!("{} [{}]", v.version, tags.join(", "))
            };
            items.push(
                TreeItem::new(&format!("version:{}", v.project), &v.project)
                    .parent("group:versions")
                    .detail(&detail)
                    .icon("icons/stonecutter.svg"),
            );
        }

        // Constants group
        if !sc.constants.is_empty() {
            items.push(
                TreeItem::new("group:constants", &format!("Constants ({})", sc.constants.len()))
                    .icon("folder")
                    .expandable(true),
            );
            for (k, val) in &sc.constants {
                let val_str = val.to_string();
                items.push(
                    TreeItem::new(&format!("const:{k}"), k)
                        .parent("group:constants")
                        .detail(&val_str),
                );
            }
        }

        // Dependencies / Targets group
        if !sc.targets.is_empty() {
            items.push(
                TreeItem::new("group:deps", &format!("Dependencies ({})", sc.targets.len()))
                    .icon("folder")
                    .expandable(true),
            );
            for (k, val) in &sc.targets {
                items.push(
                    TreeItem::new(&format!("dep:{k}"), k)
                        .parent("group:deps")
                        .detail(val),
                );
            }
        }

        // Swaps group
        if !sc.swaps.is_empty() {
            items.push(
                TreeItem::new("group:swaps", &format!("Swaps ({})", sc.swaps.len()))
                    .icon("folder")
                    .expandable(true),
            );
            for (k, val) in &sc.swaps {
                items.push(
                    TreeItem::new(&format!("swap:{k}"), k)
                        .parent("group:swaps")
                        .detail(val),
                );
            }
        }

        // Replacements group
        if !sc.replacements.is_empty() {
            items.push(
                TreeItem::new("group:replacements", &format!("Replacements ({})", sc.replacements.len()))
                    .icon("folder")
                    .expandable(true),
            );
            for (k, val) in &sc.replacements {
                items.push(
                    TreeItem::new(&format!("repl:{k}"), k)
                        .parent("group:replacements")
                        .detail(val),
                );
            }
        }

        let status = match (&sc.active, &sc.vcs) {
            (Some(a), Some(v)) if a != v => format!("Active: {a} (VCS: {v})"),
            (Some(a), _) => format!("Active: {a}"),
            (None, Some(v)) => format!("VCS: {v}"),
            _ => "Stonecutter".into(),
        };

        Ok(View::new(Body::Tree(items))
            .button(Button::new("refresh", "Refresh").icon("refresh"))
            .button(Button::new("reset", "Reset to VCS"))
            .button(Button::new("build", "Chiseled Build").icon("run"))
            .status(&status))
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        let Some(project) = ctx.project() else {
            return Ok(());
        };
        match event {
            ViewEvent::Button(id) => match id.as_str() {
                "refresh" => {
                    self.refresh_project(&project);
                }
                "reset" => {
                    let _ = self.run_gradle_task(
                        &project,
                        "Stonecutter: Reset Active Project",
                        &["Reset active project".into()],
                    )?;
                }
                "build" => {
                    let _ = self.run_gradle_task(
                        &project,
                        "Stonecutter: Chiseled Build",
                        &["chiseledBuild".into()],
                    )?;
                }
                _ => {}
            },
            ViewEvent::Activate(key) => {
                if let Some(ver) = key.strip_prefix("version:") {
                    let _ = self.switch_to_version(&project, ver)?;
                } else {
                    let sc = self.get_or_discover(&project);
                    if let Some(loc) = sc.decls.get(&key) {
                        let _ = host::open_location(&loc.path, loc.range.start.line, loc.range.start.character);
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl RunAnything for StonecutterPlugin {
    fn suggest(&mut self, project_root: &str, prefix: &str, text: &str) -> Vec<RunAnythingItem> {
        let sc = self.project_for_path(project_root);
        let mut items = Vec::new();
        let query = text.trim().to_ascii_lowercase();

        if let Some(ref sc) = sc {
            for v in &sc.versions {
                let label = format!("{prefix} active {}", v.project);
                if query.is_empty() || label.to_ascii_lowercase().contains(&query) {
                    let mut detail = format!("Switch active version to {}", v.project);
                    if sc.active.as_deref() == Some(v.project.as_str()) {
                        detail.push_str(" (active)");
                    }
                    if sc.vcs.as_deref() == Some(v.project.as_str()) {
                        detail.push_str(" (vcs)");
                    }
                    items.push(RunAnythingItem { label: label.clone(), detail: Some(detail), line: Some(label) });
                }
            }
        }

        for (sub, detail) in [
            ("reset", "Reset active version to VCS version"),
            ("chiseledBuild", "Run chiseledBuild across all Stonecutter versions"),
            ("refresh", "Refresh Stonecutter project configuration"),
        ] {
            let label = format!("{prefix} {sub}");
            if query.is_empty() || label.to_ascii_lowercase().contains(&query) {
                items.push(RunAnythingItem { label: label.clone(), detail: Some(detail.into()), line: Some(label) });
            }
        }

        items
    }

    fn run(&mut self, project_root: &str, _prefix: &str, line: &str) -> bool {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            return false;
        }
        let Some(project) = host::project_of(project_root) else {
            return false;
        };

        match parts[1] {
            "active" | "switch" => {
                if let Some(ver) = parts.get(2) {
                    let _ = self.switch_to_version(&project, ver);
                    return true;
                }
                false
            }
            "reset" => {
                let _ = self.run_gradle_task(
                    &project,
                    "Stonecutter: Reset Active Project",
                    &["Reset active project".into()],
                );
                true
            }
            "chiseledBuild" | "build" => {
                let _ = self.run_gradle_task(&project, "Stonecutter: Chiseled Build", &["chiseledBuild".into()]);
                true
            }
            "refresh" => {
                self.refresh_project(&project);
                true
            }
            _ => false,
        }
    }
}

impl CommitChecks for StonecutterPlugin {
    fn check(&mut self, _check: &str, _draft: &CommitDraft, ctx: &Invocation) -> Result<Vec<CommitProblem>, Error> {
        if !self.commit_check_enabled() {
            return Ok(Vec::new());
        }
        let Some(project) = ctx.project() else {
            return Ok(Vec::new());
        };
        let sc = self.refresh_project(&project);
        if !sc.is_stonecutter {
            return Ok(Vec::new());
        }
        if let (Some(active), Some(vcs)) = (&sc.active, &sc.vcs)
            && active != vcs
        {
            let mut problem = CommitProblem::new(format!(
                "Active Stonecutter version is `{active}`, but VCS version is `{vcs}`. Run 'Reset active project' before committing."
            ));
            if let Some(loc) = sc.active_location {
                problem = problem.at(loc);
            }
            return Ok(vec![problem]);
        }
        Ok(Vec::new())
    }
}

fn is_gradle_or_props(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    lower.ends_with("stonecutter.gradle.kts")
        || lower.ends_with("stonecutter.gradle")
        || lower.ends_with("settings.gradle.kts")
        || lower.ends_with("settings.gradle")
        || lower.ends_with("build.gradle.kts")
        || lower.ends_with("build.gradle")
        || lower.ends_with("gradle.properties")
}

register_plugin!(
    StonecutterPlugin,
    providers,
    semantic_tokens,
    diagnostics,
    hover,
    inlay_hints,
    language_features,
    rename,
    views,
    run_anything,
    commit_checks,
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::{Comparator, Version};
    use openidea_plugin::mock::MockHost;

    fn setup_stonecutter_host() -> MockHost {
        let host = MockHost::install();
        host.add_file(
            "/project/settings.gradle.kts",
            r#"
plugins {
    id("dev.kikugie.stonecutter") version "0.6"
}
stonecutter {
    centralScript = "build.gradle.kts"
    create(rootProject) {
        versions("1.20.1", "1.20.4", "1.21.1", "1.21.4")
        vcsVersion = "1.21.1"
    }
}
"#,
        );
        host.add_file(
            "/project/stonecutter.gradle.kts",
            r#"
plugins {
    id("dev.kikugie.stonecutter")
}
stonecutter active "1.21.4"
"#,
        );
        host.add_file(
            "/project/build.gradle.kts",
            r#"
stonecutter {
    const("fabric", true)
    const("forge", false)
    swap("mod_id", "\"mymod\"")
    dependency("fapi", "0.110.0")
    replacements.string("old_api")
}
"#,
        );
        host
    }

    #[test]
    fn version_parsing_and_comparison() {
        let v1 = Version::parse("1.20.1").unwrap();
        let v2 = Version::parse("1.21").unwrap();
        let v2_zero = Version::parse("1.21.0").unwrap();
        let v2_rc = Version::parse("1.21.0-rc.1").unwrap();
        let v2_wild = Version::parse("1.21-*").unwrap();

        assert!(v1 < v2);
        assert_eq!(v2, v2_zero);
        assert!(v2_wild < v2_rc);
        assert!(v2_rc < v2);

        assert!(Comparator::Major.evaluate_version(&Version::parse("1.21.4").unwrap(), &v1));
        assert!(!Comparator::Major.evaluate_version(&Version::parse("2.0.0").unwrap(), &v1));
        assert!(Comparator::Minor.evaluate_version(&Version::parse("1.20.6").unwrap(), &v1));
        assert!(!Comparator::Minor.evaluate_version(&v2, &v1));
    }

    #[test]
    fn discovers_stonecutter_project_config() {
        let host = setup_stonecutter_host();
        let mut plugin = StonecutterPlugin::default();
        let proj = host.invocation().project().unwrap();
        let sc = plugin.get_or_discover(&proj);

        assert!(sc.is_stonecutter);
        assert_eq!(sc.active.as_deref(), Some("1.21.4"));
        assert_eq!(sc.vcs.as_deref(), Some("1.21.1"));
        assert_eq!(
            sc.versions.iter().map(|v| v.project.as_str()).collect::<Vec<_>>(),
            vec!["1.20.1", "1.20.4", "1.21.1", "1.21.4"]
        );
        assert_eq!(sc.constants.get("fabric"), Some(&true));
        assert_eq!(sc.constants.get("forge"), Some(&false));
        assert_eq!(sc.swaps.get("mod_id").map(String::as_str), Some("\"mymod\""));
        assert_eq!(sc.targets.get("fapi").map(String::as_str), Some("0.110.0"));
        assert!(sc.replacements.contains_key("old_api"));
    }

    #[test]
    fn stitcher_semantic_tokens_and_folding() {
        let host = setup_stonecutter_host();
        let code = "\
public class Demo {
    //? if >=1.21 && fabric {
    void foo() {}
    //?} elif >=1.20.4 {
    /*void foo() {}*/
    //?} else {
    /*void foo() {}*/
    //?}
}
";
        host.open_editor("/project/src/Demo.java", "java", code, &[]);
        let doc = host.provider_document().unwrap();
        let mut plugin = StonecutterPlugin::default();

        let tokens = plugin.semantic_tokens(&doc);
        assert!(tokens.len() >= 10, "expected Stitcher semantic tokens, got {}", tokens.len());

        let folds = plugin.folding(&doc);
        assert_eq!(folds.len(), 3, "expected 3 foldable Stitcher blocks");
        assert_eq!((folds[0].start_line, folds[0].end_line), (1, 3));
        assert_eq!((folds[1].start_line, folds[1].end_line), (3, 5));
        assert_eq!((folds[2].start_line, folds[2].end_line), (5, 7));
    }

    #[test]
    fn diagnostics_catch_dead_branch_unknown_const_and_unclosed_scope() {
        let host = setup_stonecutter_host();
        let code = "\
//? >=1.22 {
int x = 1;
//? unknown_flag
";
        host.open_editor("/project/src/Demo.java", "java", code, &[]);
        let mut plugin = StonecutterPlugin::default();
        let doc = host.provider_document().unwrap();
        let diags = plugin.diagnostics(&doc);

        let codes: Vec<&str> = diags.iter().filter_map(|d| d.code.as_deref()).collect();
        assert!(codes.contains(&"dead-branch"), "expected dead-branch diagnostic, got {codes:?}");
        assert!(codes.contains(&"layout-structure"), "expected unclosed scope diagnostic, got {codes:?}");
        assert!(codes.contains(&"unknown-constant"), "expected unknown-constant diagnostic, got {codes:?}");
    }

    #[test]
    fn inlay_hints_and_hover_evaluate_branches() {
        let host = setup_stonecutter_host();
        let code = "//? if >=1.21 && fabric {\nvoid a() {}\n//?}\n";
        host.open_editor("/project/src/Demo.java", "java", code, &[]);
        let doc = host.provider_document().unwrap();
        let mut plugin = StonecutterPlugin::default();

        let hints = plugin.inlay_hints(&doc, Range::new(Position::new(0, 0), Position::new(5, 0)));
        let labels: Vec<&str> = hints.iter().map(|h| h.label.as_str()).collect();
        assert!(labels.contains(&"(true)"), "expected constant hint `(true)`, got {labels:?}");
        assert!(
            labels.contains(&"1.21.1, 1.21.4"),
            "expected version coverage hint `1.21.1, 1.21.4`, got {labels:?}"
        );

        let hover = plugin.hover(&doc, Position::new(0, 5)).expect("expected hover");
        assert!(hover.markdown.contains("Active (true)"));
        assert!(hover.markdown.contains("1.21.1"));
        assert!(hover.markdown.contains("1.21.4"));
    }

    #[test]
    fn completion_definition_code_actions_and_rename() {
        let host = setup_stonecutter_host();
        let code = "//? >=1.21 && fabric\nint x = 1;\n//? fabric\n";
        host.open_editor("/project/src/Demo.java", "java", code, &[]);
        let doc = host.provider_document().unwrap();
        let mut plugin = StonecutterPlugin::default();

        // Completion inside condition
        let items = plugin.completion(&doc, Position::new(0, 14), None);
        assert!(items.iter().any(|i| i.label == "fabric"));
        assert!(items.iter().any(|i| i.label == "1.21.4"));

        // Go-to-definition on `fabric` -> build.gradle.kts
        let defs = plugin.definition(&doc, Position::new(0, 16));
        assert_eq!(defs.len(), 1);
        assert!(defs[0].path.ends_with("build.gradle.kts"));

        // Code actions: flip && -> || and convert to closed block scope
        let actions = plugin.code_actions(&doc, Range::new(Position::new(0, 11), Position::new(0, 13)));
        assert!(actions.iter().any(|a| a.title.contains("Replace `&&` with `||`")));
        assert!(actions.iter().any(|a| a.title.contains("closed block scope")));

        // Rename `fabric` -> `fabric_loader` updates both comments
        let prep = plugin.prepare_rename(&doc, Position::new(0, 16)).unwrap();
        assert_eq!(prep.placeholder.as_deref(), Some("fabric"));
        let renamed = plugin.rename(&doc, Position::new(0, 16), "fabric_loader").unwrap();
        assert_eq!(renamed.len(), 1);
        assert_eq!(renamed[0].1.len(), 2);
    }

    #[test]
    fn views_run_anything_and_commit_check() {
        let host = setup_stonecutter_host();
        let mut plugin = StonecutterPlugin::default();
        let inv = host.invocation();

        // Sidebar view renders versions & constants
        let view = plugin.render(VIEW_ID, None, &inv).unwrap();
        match view.body {
            Body::Tree(items) => {
                assert!(items.iter().any(|i| i.key == "version:1.21.4"));
                assert!(items.iter().any(|i| i.key == "const:fabric"));
            }
            other => panic!("expected Body::Tree, got {other:?}"),
        }

        // Run Anything suggestions
        let suggestions = plugin.suggest("/project", "sc", "sc active");
        assert!(suggestions.iter().any(|s| s.label == "sc active 1.21.4"));

        // Commit check warns because active (1.21.4) != vcs (1.21.1)
        let draft = CommitDraft::default();
        let problems = plugin.check("active-version-check", &draft, &inv).unwrap();
        assert_eq!(problems.len(), 1);
        assert!(problems[0].message.contains("1.21.4"));
        assert!(problems[0].message.contains("1.21.1"));

        // Toggling commit check disables it
        plugin.run_command("toggle-commit-check", &inv, None).unwrap();
        let problems_after = plugin.check("active-version-check", &draft, &inv).unwrap();
        assert!(problems_after.is_empty());
    }
}
