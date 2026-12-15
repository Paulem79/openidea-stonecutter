# Stonecutter Dev for OpenIDEA (`paulem.stonecutter`)

Recreation for [OpenIDEA](https://github.com/l0ng-ai/openidea) of the official [Stonecutter Dev](https://plugins.jetbrains.com/plugin/25044-stonecutter-dev/) IntelliJ plugin (`stonecutter/intellij-plugin`).

## Features

- **Stitcher In-Comment Language Support** (`//?`, `//$`, `//~`, `/*? ... */`, `#?`, `--?`, `<!--? ... -->`):
  - Semantic syntax highlighting for markers, keywords (`if`, `elif`, `else`, `as`), comparators (`>=`, `<=`, `>`, `<`, `=`, `!=`, `^`, `~`), logical operators (`&&`, `||`, `!`), versions, constants, dependencies, swaps, replacements, and inline `*...*` comments.
  - Real-time diagnostics & inspections: syntax errors, invalid version strings, unknown constants/dependencies/swaps/replacements, unclosed/unmatched `{ ... }` scopes, dead branches, always-true branches, and `stonecutter.gradle[.kts]` active version checks.
  - Code completion for keywords, comparators, project versions, constants, dependencies, swaps, replacements, and block snippets.
  - Hover tooltips showing active evaluation state, matching project versions, constant values, dependency versions, and swap templates.
  - Inlay hints showing resolved constant/dependency values (`(true)`, `(0.110.0)`) and matching branch versions (`1.21.1, 1.21.4` or `never`).
  - Quick fixes & intentions: convert between single-line and `{ ... }` block scope, flip `&&` ↔ `||`, and remove dead branches.
  - Go to Definition from Stitcher comments to `settings.gradle[.kts]`, `stonecutter.gradle[.kts]`, and `build.gradle[.kts]`.
  - Code folding for `{ ... }` Stitcher blocks, document highlights, gutter switch actions on inactive branches, and inline identifier rename.
- **Version Switching & Project Tooling**:
  - **Status Bar Dropdown**: Displays the active Stonecutter version (and VCS version when different) with a one-click menu to switch versions, reset to VCS, or run `chiseledBuild`.
  - **Stonecutter Tool Window**: Right-sidebar tree listing Versions, Constants, Dependencies, Swaps, and Replacements (double-click a version to switch, or a symbol to jump to its declaration).
  - **Run Anything** (`stonecutter` / `sc`): `sc active <version>`, `sc reset`, `sc chiseledBuild`, `sc refresh`.
  - **Commands & Shortcuts**: Switch Active Version (`Ctrl+Alt+S` / `Cmd+Alt+S`), Next/Previous Version, Reset to VCS, Chiseled Build, Evaluate Stitcher Expression, and Toggle Commit Check.
  - **Before-Commit VCS Check**: Warns before committing if the active Stonecutter version differs from `vcsVersion`.

## Build & Test

```sh
cargo test                       # run unit tests against the mock host
openidea-plugin build            # compile dist/plugin.wasm and validate the package
openidea-plugin link             # load this folder in OpenIDEA (Settings › Plugins)
```

## Capabilities & Permissions

- **Required (Low risk)**:
  - `project.read`: Reads `settings.gradle[.kts]`, `stonecutter.gradle[.kts]`, `build.gradle[.kts]`, and `versions/*/gradle.properties` to discover versions, constants, swaps, and dependencies.
  - `editor.read`: Reads open editor documents for Stitcher comment analysis and quick actions.
  - `events`: Refreshes Stonecutter metadata and the status bar when project files or active editors change.
  - `storage`: Persists plugin preferences (such as enabling/disabling the before-commit active version check).
- **Optional**:
  - `process:gradlew` *(High risk)*: Runs the project's Gradle wrapper (`gradlew`) in the project root when you explicitly invoke one of the following actions:
    - **Version switching** (Status Bar dropdown, *Switch Active Version…*, *Next/Previous Version*, Tool Window version double-click, inactive-branch gutter action, or Run Anything `stonecutter active <version>` / `sc active <version>`): runs `"Set active project to <version>"`.
    - **Reset to VCS** (Status Bar menu, *Reset Active Version to VCS*, Tool Window *Reset to VCS* button, or Run Anything `sc reset`): runs `"Reset active project"`.
    - **Chiseled build** (Status Bar menu, *Run Chiseled Build*, Tool Window *Chiseled Build* button, or Run Anything `sc chiseledBuild`): runs `chiseledBuild`.
  - `process:gradle` *(High risk)*: Fallback to the system `gradle` executable for the same actions above if no project Gradle wrapper is found or `process:gradlew` is not granted.
  - `vcs.read` *(Low risk)*: Checks before committing whether the active Stonecutter version matches `vcsVersion`.
  - `clipboard` *(Medium risk)*: Copies the `./gradlew ...` command to the clipboard when Gradle execution permission is declined.

### Behavior if Gradle execution is declined

If both `process:gradlew` and `process:gradle` are declined, the plugin never spawns any local process. All Stitcher language features (highlighting, diagnostics, completion, hover, inlay hints, quick fixes, folding, rename, go-to-definition), the Stonecutter tool window, and the before-commit check continue to work normally. Invoking a version switch, reset, or build action displays a notification with the exact `./gradlew ...` command to run manually (and copies it to the clipboard if `clipboard` is granted).
