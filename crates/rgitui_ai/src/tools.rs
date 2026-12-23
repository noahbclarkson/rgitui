//! AI tool definitions and execution for commit message generation.
//!
//! Tools allow the AI model to request additional context about the repository
//! to generate more accurate commit messages.

use anyhow::Result;
use rgitui_git::git_command;
use std::path::{Path, PathBuf};

use crate::diff_filter::{render_files, split_unified_diff};

/// Maximum number of commits to return for history tools.
const MAX_COMMITS: usize = 10;

/// Maximum file size to read (in bytes).
const MAX_FILE_SIZE: usize = 100_000;

/// Maximum diff size to return (in bytes).
const MAX_DIFF_SIZE: usize = 100_000;

/// Maximum directory depth for file tree.
const MAX_TREE_DEPTH: usize = 5;

/// Total tool output a single generation may accumulate.
///
/// The per-call caps above are not a budget: repeated `get_diff` calls could
/// add 100 KB apiece on top of the base prompt. Once this is exhausted the
/// remaining calls are refused with a message the model can act on.
pub const MAX_TOOL_OUTPUT_BUDGET: usize = 200_000;

/// Filenames that must never be uploaded to a third-party API, regardless of
/// how the model asks for them.
///
/// The path-traversal check alone was not enough: `get_file_content("../.env")`
/// was correctly rejected, but `get_file_content(".env")` was accepted, and a
/// `DATABASE_URL=postgres://user:pass@…` went to the provider and was echoed
/// back into the conversation for every remaining iteration. There is no
/// consent step for that, so the only safe answer is not to read them.
const DENIED_FILE_NAMES: &[&str] = &[
    ".npmrc",
    ".netrc",
    "_netrc",
    ".pgpass",
    ".pypirc",
    ".htpasswd",
    ".git-credentials",
    ".dockercfg",
    ".dockerconfigjson",
    "kubeconfig",
    "service-account.json",
    "service_account.json",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];

/// Filename prefixes that are denied wherever they appear.
const DENIED_FILE_PREFIXES: &[&str] = &[
    ".env",
    "credentials",
    "secrets",
    "id_rsa",
    "id_ed25519",
    "terraform.tfstate",
];

/// Extensions that carry keys, certificates or the values of secrets.
const DENIED_FILE_EXTENSIONS: &[&str] = &[
    "pem", "key", "p12", "pfx", "jks", "keystore", "asc", "env", "tfstate", "tfvars",
];

/// Why a path was refused. Each maps to a sentence the model can act on rather
/// than a bare I/O error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeniedReason {
    GitInternals,
    Credentials,
}

impl DeniedReason {
    fn message(self, path: &str) -> String {
        match self {
            DeniedReason::GitInternals => format!(
                "Refused: {} is inside .git/, which can contain remote URLs with embedded tokens.",
                path
            ),
            DeniedReason::Credentials => format!(
                "Refused: {} looks like a credentials file and is never sent to an AI provider.",
                path
            ),
        }
    }
}

/// Whether a repo-relative path is one the AI must never read.
///
/// Pure and case-insensitive, and it inspects every path component so a
/// denied file cannot be reached through a subdirectory.
pub fn denied_path(relative_path: &str) -> Option<DeniedReason> {
    let normalized = relative_path.replace('\\', "/");
    let components: Vec<&str> = normalized
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();

    if components
        .iter()
        .any(|part| part.eq_ignore_ascii_case(".git"))
    {
        return Some(DeniedReason::GitInternals);
    }

    let file_name = components.last()?.to_ascii_lowercase();

    // Docker keeps registry logins in a file whose own name says nothing.
    let folder = components.iter().rev().nth(1);
    if file_name == "config.json" && folder.is_some_and(|f| f.eq_ignore_ascii_case(".docker")) {
        return Some(DeniedReason::Credentials);
    }
    if DENIED_FILE_NAMES.contains(&file_name.as_str()) {
        return Some(DeniedReason::Credentials);
    }
    if DENIED_FILE_PREFIXES
        .iter()
        .any(|prefix| file_name.starts_with(prefix))
    {
        return Some(DeniedReason::Credentials);
    }
    if let Some((_, extension)) = file_name.rsplit_once('.') {
        if DENIED_FILE_EXTENSIONS.contains(&extension) {
            return Some(DeniedReason::Credentials);
        }
    }

    None
}

/// Whether git ignores this path. A file the repository deliberately excludes
/// is not part of the change being described, and is the usual home for local
/// secrets that no denylist can enumerate.
fn is_git_ignored(repo_path: &Path, relative_path: &str) -> bool {
    git_command()
        .args(["check-ignore", "-q", "--no-index", "--"])
        .arg(relative_path)
        .current_dir(repo_path)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

/// The file `relative_path` really names, when its content may be sent to a
/// provider; otherwise a sentence saying why not.
///
/// Everything that reads a file for a prompt goes through here. The path is
/// followed to its end first: a symlink committed under an innocent name can
/// lead out of the repository, into `.git/`, or to an ignored file where a
/// local secret lives.
pub(crate) fn resolve_readable(repo_path: &Path, relative_path: &str) -> Result<PathBuf, String> {
    if let Some(reason) = denied_path(relative_path) {
        return Err(reason.message(relative_path));
    }
    let canonical_repo = repo_path
        .canonicalize()
        .map_err(|e| format!("Failed to canonicalize repo path: {}", e))?;
    let canonical_file = repo_path
        .join(relative_path)
        .canonicalize()
        .map_err(|_| format!("File not found: {}", relative_path))?;
    let Ok(resolved) = canonical_file.strip_prefix(&canonical_repo) else {
        return Err(format!("Path outside repository: {}", relative_path));
    };

    let resolved_name = resolved.to_string_lossy();
    if let Some(reason) = denied_path(&resolved_name) {
        return Err(reason.message(relative_path));
    }
    if resolved != Path::new(relative_path) && is_git_ignored(repo_path, &resolved_name) {
        return Err(format!(
            "Refused: {} resolves to git-ignored {}, which may hold local secrets.",
            relative_path, resolved_name
        ));
    }
    Ok(canonical_file)
}

/// Truncate a string to at most `max` bytes without splitting a multi-byte
/// UTF-8 character. Returns a prefix whose length is the largest char boundary
/// at or below `max`, so slicing never panics on repo-controlled content.
pub(crate) fn safe_truncate(s: &str, max: usize) -> &str {
    let mut end = max.min(s.len());
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Tool names used by the AI.
pub const TOOL_GET_FILE_CONTENT: &str = "get_file_content";
pub const TOOL_GET_RECENT_COMMITS: &str = "get_recent_commits";
pub const TOOL_GET_FILE_HISTORY: &str = "get_file_history";
pub const TOOL_GET_DIFF: &str = "get_diff";
pub const TOOL_GET_BRANCH_LIST: &str = "get_branch_list";
pub const TOOL_GET_FILE_TREE: &str = "get_file_tree";

/// Tool definitions for Anthropic's tool-calling API.
pub fn anthropic_tool_definitions() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "name": TOOL_GET_FILE_CONTENT,
            "description": "Get the content of a file in the repository. Use this to understand the context of changes in specific files.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path to the file from the repository root"
                    }
                },
                "required": ["path"]
            }
        }),
        serde_json::json!({
            "name": TOOL_GET_RECENT_COMMITS,
            "description": "Get recent commit messages from the repository. Use this to understand the commit message style and patterns used in this project.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "count": {
                        "type": "integer",
                        "description": "Number of recent commits to retrieve (default: 5, max: 10)"
                    }
                },
                "required": []
            }
        }),
        serde_json::json!({
            "name": TOOL_GET_FILE_HISTORY,
            "description": "Get the commit history for a specific file. Use this to understand how a file has evolved and what kinds of changes are typically made.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path to the file from the repository root"
                    },
                    "count": {
                        "type": "integer",
                        "description": "Number of commits to retrieve (default: 5, max: 10)"
                    }
                },
                "required": ["path"]
            }
        }),
        serde_json::json!({
            "name": TOOL_GET_DIFF,
            "description": "Get the diff for staged changes, unstaged changes, or a specific commit. The staged diff is ALREADY included in your instructions, so only call this with kind='staged' if you need more of it than was shown there. Unstaged changes are not part of the commit being described.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string",
                        "enum": ["staged", "unstaged", "commit"],
                        "description": "Type of diff: 'staged' for staged changes, 'unstaged' for unstaged changes, 'commit' for a specific commit"
                    },
                    "commit": {
                        "type": "string",
                        "description": "Commit SHA (required when kind='commit', can be short SHA)"
                    }
                },
                "required": ["kind"]
            }
        }),
        serde_json::json!({
            "name": TOOL_GET_BRANCH_LIST,
            "description": "Get a list of all branches in the repository. Rarely useful for describing a change: branch names are not part of the commit.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "include_remote": {
                        "type": "boolean",
                        "description": "Include remote branches (default: true)"
                    }
                },
                "required": []
            }
        }),
        serde_json::json!({
            "name": TOOL_GET_FILE_TREE,
            "description": "Get the file tree structure of the repository. Rarely useful for describing a change: prefer get_file_content on a file that is actually in the diff.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Relative path to start from (default: root)"
                    },
                    "max_depth": {
                        "type": "integer",
                        "description": "Maximum depth to traverse (default: 3, max: 5)"
                    }
                },
                "required": []
            }
        }),
    ]
}

/// Tool definitions for OpenAI's function calling API.
pub fn openai_tool_definitions() -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_FILE_CONTENT,
                "description": "Get the content of a file in the repository. Use this to understand the context of changes in specific files.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to the file from the repository root"
                        }
                    },
                    "required": ["path"]
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_RECENT_COMMITS,
                "description": "Get recent commit messages from the repository. Use this to understand the commit message style and patterns used in this project.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "count": {
                            "type": "integer",
                            "description": "Number of recent commits to retrieve (default: 5, max: 10)"
                        }
                    },
                    "required": []
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_FILE_HISTORY,
                "description": "Get the commit history for a specific file. Use this to understand how a file has evolved and what kinds of changes are typically made.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to the file from the repository root"
                        },
                        "count": {
                            "type": "integer",
                            "description": "Number of commits to retrieve (default: 5, max: 10)"
                        }
                    },
                    "required": ["path"]
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_DIFF,
                "description": "Get the diff for staged changes, unstaged changes, or a specific commit. The staged diff is ALREADY included in your instructions, so only call this with kind='staged' if you need more of it than was shown there. Unstaged changes are not part of the commit being described.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["staged", "unstaged", "commit"],
                            "description": "Type of diff: 'staged' for staged changes, 'unstaged' for unstaged changes, 'commit' for a specific commit"
                        },
                        "commit": {
                            "type": "string",
                            "description": "Commit SHA (required when kind='commit', can be short SHA)"
                        }
                    },
                    "required": ["kind"]
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_BRANCH_LIST,
                "description": "Get a list of all branches in the repository. Rarely useful for describing a change: branch names are not part of the commit.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "include_remote": {
                            "type": "boolean",
                            "description": "Include remote branches (default: true)"
                        }
                    },
                    "required": []
                }
            }
        }),
        serde_json::json!({
            "type": "function",
            "function": {
                "name": TOOL_GET_FILE_TREE,
                "description": "Get the file tree structure of the repository. Rarely useful for describing a change: prefer get_file_content on a file that is actually in the diff.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to start from (default: root)"
                        },
                        "max_depth": {
                            "type": "integer",
                            "description": "Maximum depth to traverse (default: 3, max: 5)"
                        }
                    },
                    "required": []
                }
            }
        }),
    ]
}

/// Tool definitions for Gemini's function calling API.
pub fn gemini_tool_definitions() -> serde_json::Value {
    serde_json::json!({
        "function_declarations": [
            {
                "name": TOOL_GET_FILE_CONTENT,
                "description": "Get the content of a file in the repository. Use this to understand the context of changes in specific files.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to the file from the repository root"
                        }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": TOOL_GET_RECENT_COMMITS,
                "description": "Get recent commit messages from the repository. Use this to understand the commit message style and patterns used in this project.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "count": {
                            "type": "integer",
                            "description": "Number of recent commits to retrieve (default: 5, max: 10)"
                        }
                    },
                    "required": []
                }
            },
            {
                "name": TOOL_GET_FILE_HISTORY,
                "description": "Get the commit history for a specific file. Use this to understand how a file has evolved and what kinds of changes are typically made.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to the file from the repository root"
                        },
                        "count": {
                            "type": "integer",
                            "description": "Number of commits to retrieve (default: 5, max: 10)"
                        }
                    },
                    "required": ["path"]
                }
            },
            {
                "name": TOOL_GET_DIFF,
                "description": "Get the diff for staged changes, unstaged changes, or a specific commit. The staged diff is ALREADY included in your instructions, so only call this with kind='staged' if you need more of it than was shown there. Unstaged changes are not part of the commit being described.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "kind": {
                            "type": "string",
                            "enum": ["staged", "unstaged", "commit"],
                            "description": "Type of diff: 'staged' for staged changes, 'unstaged' for unstaged changes, 'commit' for a specific commit"
                        },
                        "commit": {
                            "type": "string",
                            "description": "Commit SHA (required when kind='commit', can be short SHA)"
                        }
                    },
                    "required": ["kind"]
                }
            },
            {
                "name": TOOL_GET_BRANCH_LIST,
                "description": "Get a list of all branches in the repository. Rarely useful for describing a change: branch names are not part of the commit.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "include_remote": {
                            "type": "boolean",
                            "description": "Include remote branches (default: true)"
                        }
                    },
                    "required": []
                }
            },
            {
                "name": TOOL_GET_FILE_TREE,
                "description": "Get the file tree structure of the repository. Rarely useful for describing a change: prefer get_file_content on a file that is actually in the diff.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Relative path to start from (default: root)"
                        },
                        "max_depth": {
                            "type": "integer",
                            "description": "Maximum depth to traverse (default: 3, max: 5)"
                        }
                    },
                    "required": []
                }
            }
        ]
    })
}

/// A tool call from the AI model.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Result of executing a tool.
#[derive(Debug, Clone)]
pub struct ToolResult {
    pub call_id: String,
    pub result: Result<String, String>,
}

/// What the model is told when it asks for something it has already been given.
const ALREADY_ANSWERED: &str =
    "You already called this tool with these arguments in this conversation. Its result is \
     above — re-read it rather than asking again, and write the commit message.";

/// Tracks how much tool output a single generation has accumulated, so the
/// per-call caps add up to a bounded whole, and which calls have already been
/// answered, so a repeat costs neither a round trip's worth of budget nor the
/// work of producing it.
#[derive(Debug, Default)]
pub struct ToolBudget {
    used: usize,
    answered: std::collections::HashSet<String>,
}

impl ToolBudget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn remaining(&self) -> usize {
        MAX_TOOL_OUTPUT_BUDGET.saturating_sub(self.used)
    }

    /// Record `call` and report whether it was already answered.
    ///
    /// A model that reads a truncation marker tends to ask for the same thing
    /// again; without this, two identical `get_diff` calls could spend the
    /// whole budget on two copies of one diff.
    fn is_repeat(&mut self, call: &ToolCall) -> bool {
        !self
            .answered
            .insert(format!("{}\u{0}{}", call.name, call.arguments))
    }

    /// Charge `output` against the budget, trimming it to what is left. The
    /// model is told when a result was cut short so it does not treat a
    /// truncated listing as complete.
    pub fn charge(&mut self, output: String) -> String {
        let remaining = self.remaining();
        if remaining == 0 {
            return "Tool output budget exhausted for this generation. Answer with what you \
                    already have."
                .to_string();
        }
        if output.len() <= remaining {
            self.used += output.len();
            return output;
        }
        self.used = MAX_TOOL_OUTPUT_BUDGET;
        let trimmed = safe_truncate(&output, remaining);
        let cut = trimmed.rfind('\n').unwrap_or(trimmed.len());
        format!(
            "{}\n\n[tool output truncated -- the budget for this generation is spent]",
            &trimmed[..cut]
        )
    }
}

/// Execute a tool call and return the result.
pub fn execute_tool(call: &ToolCall, repo_path: &Path) -> ToolResult {
    execute_tool_within(call, repo_path, &mut ToolBudget::new())
}

/// Execute a tool call, charging its output against a per-generation budget.
pub fn execute_tool_within(
    call: &ToolCall,
    repo_path: &Path,
    budget: &mut ToolBudget,
) -> ToolResult {
    let result = if budget.is_repeat(call) {
        Ok(ALREADY_ANSWERED.to_string())
    } else {
        match execute_tool_uncharged(call, repo_path) {
            Ok(output) => Ok(budget.charge(output)),
            Err(error) => Err(error),
        }
    };

    ToolResult {
        call_id: call.id.clone(),
        result,
    }
}

fn execute_tool_uncharged(call: &ToolCall, repo_path: &Path) -> Result<String, String> {
    match call.name.as_str() {
        TOOL_GET_FILE_CONTENT => {
            let path = call.arguments["path"].as_str().unwrap_or("");
            execute_get_file_content(repo_path, path)
        }
        TOOL_GET_RECENT_COMMITS => {
            let count = call.arguments["count"].as_u64().unwrap_or(5) as usize;
            execute_get_recent_commits(repo_path, count.min(MAX_COMMITS))
        }
        TOOL_GET_FILE_HISTORY => {
            let path = call.arguments["path"].as_str().unwrap_or("");
            let count = call.arguments["count"].as_u64().unwrap_or(5) as usize;
            execute_get_file_history(repo_path, path, count.min(MAX_COMMITS))
        }
        TOOL_GET_DIFF => {
            let kind = call.arguments["kind"].as_str().unwrap_or("staged");
            let commit = call.arguments["commit"].as_str().unwrap_or("");
            execute_get_diff(repo_path, kind, commit)
        }
        TOOL_GET_BRANCH_LIST => {
            let include_remote = call.arguments["include_remote"].as_bool().unwrap_or(true);
            execute_get_branch_list(repo_path, include_remote)
        }
        TOOL_GET_FILE_TREE => {
            let path = call.arguments["path"].as_str().unwrap_or("");
            let max_depth = call.arguments["max_depth"].as_u64().unwrap_or(3) as usize;
            execute_get_file_tree(repo_path, path, max_depth.min(MAX_TREE_DEPTH))
        }
        _ => Err(format!("Unknown tool: {}", call.name)),
    }
}

/// Get the content of a file in the repository.
///
/// Denial happens before the read, in order: git internals, then the
/// credentials denylist, then git-ignored files, then the traversal check.
/// Only after all four does anything touch the file.
fn execute_get_file_content(repo_path: &Path, relative_path: &str) -> Result<String, String> {
    if let Some(reason) = denied_path(relative_path) {
        return Err(reason.message(relative_path));
    }
    if is_git_ignored(repo_path, relative_path) {
        return Err(format!(
            "Refused: {} is git-ignored, so it is not part of the change and may hold local secrets.",
            relative_path
        ));
    }

    let canonical_file = resolve_readable(repo_path, relative_path)?;

    // Check file size
    let metadata = std::fs::metadata(&canonical_file)
        .map_err(|e| format!("Failed to read file metadata: {}", e))?;

    if metadata.len() as usize > MAX_FILE_SIZE {
        return Err(format!(
            "File too large ({} bytes, max {})",
            metadata.len(),
            MAX_FILE_SIZE
        ));
    }

    let bytes =
        std::fs::read(&canonical_file).map_err(|e| format!("Failed to read file: {}", e))?;

    // Say "not text" explicitly rather than surfacing a raw `read_to_string`
    // encoding error, which reads like a bug in rgitui.
    String::from_utf8(bytes).map_err(|_| format!("{} is not a UTF-8 text file.", relative_path))
}

/// Get recent commit messages from the repository.
fn execute_get_recent_commits(repo_path: &Path, count: usize) -> Result<String, String> {
    let output = git_command()
        .args([
            "log",
            &format!("-{}", count),
            "--pretty=format:%h %s",
            "--no-merges",
        ])
        .current_dir(repo_path)
        .output()
        .map_err(|e| format!("Failed to run git log: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git log failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(stdout.into_owned())
}

/// Get commit history for a specific file.
fn execute_get_file_history(
    repo_path: &Path,
    relative_path: &str,
    count: usize,
) -> Result<String, String> {
    let output = git_command()
        .args([
            "log",
            &format!("-{}", count),
            "--pretty=format:%h %s (%cr)",
            "--no-merges",
            "--",
            relative_path,
        ])
        .current_dir(repo_path)
        .output()
        .map_err(|e| format!("Failed to run git log: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git log failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    if stdout.is_empty() {
        return Ok(format!("No commits found for file: {}", relative_path));
    }

    Ok(stdout.into_owned())
}

/// Get diff for staged, unstaged, or a specific commit.
fn execute_get_diff(repo_path: &Path, kind: &str, commit: &str) -> Result<String, String> {
    // The filter finds files by git's own headers, so nothing in the user's
    // configuration may change how those are written. A rename is shown as a
    // deletion and an addition, so that the filter sees what left the old file
    // and can hold it back under the new name (`withheld_files`).
    const PLAIN_DIFF: [&str; 7] = [
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--no-renames",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
    ];
    let (command, target): (&str, Vec<String>) = match kind {
        "staged" => ("diff", vec!["--cached".into()]),
        "unstaged" => ("diff", Vec::new()),
        "commit" => {
            if commit.is_empty() {
                return Err("Commit SHA required when kind='commit'".to_string());
            }
            // A colon reaches a blob or tree object spec (`HEAD:.env`, `:.env`),
            // which would make `git show` print file contents without a
            // `diff --git` section for the filter to withhold.
            if commit.starts_with('-') || commit.contains(':') {
                return Err(format!("Invalid commit ref: {}", commit));
            }
            // Resolve the argument to a commit first so a blob, tree or tag
            // cannot reach `git show` as something other than a commit diff.
            let resolved = git_command()
                .args([
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{commit}^{{commit}}"),
                ])
                .current_dir(repo_path)
                .output()
                .map_err(|e| format!("Failed to resolve commit: {}", e))?;
            if !resolved.status.success() {
                return Err(format!("Not a commit ref: {}", commit));
            }
            let sha = String::from_utf8_lossy(&resolved.stdout).trim().to_string();
            ("show", vec!["--end-of-options".into(), sha])
        }
        _ => {
            return Err(format!(
                "Invalid diff kind: {}. Use 'staged', 'unstaged', or 'commit'",
                kind
            ))
        }
    };

    let output = git_command()
        .arg(command)
        .args(PLAIN_DIFF)
        .args(&target)
        .current_dir(repo_path)
        .output()
        .map_err(|e| format!("Failed to run git diff: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git diff failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    if stdout.is_empty() {
        return Ok(format!("No {} changes", kind));
    }

    // A clean merge or an empty commit has a message and no files. The commit
    // was resolved above, so there is no file content here to hold back.
    if kind == "commit" && split_unified_diff(&stdout).1.is_empty() {
        return Ok(format!(
            "{}\n[no file changes of its own: a merge or an empty commit]\n",
            safe_truncate(&stdout, MAX_DIFF_SIZE / 4).trim_end()
        ));
    }

    Ok(filter_diff_output(repo_path, &stdout))
}

/// Pass `git diff`/`git show` output through the rule set the prompt uses:
/// credentials withheld, lockfiles and generated files summarised, and the
/// size budget shared between files. Without this the tool handed over the
/// very content the prompt had just kept back.
fn filter_diff_output(repo_path: &Path, output: &str) -> String {
    let (preamble, mut files) = split_unified_diff(output);
    // During a conflict the index has no single version to compare, and git
    // names the file instead of showing it.
    let only_unmerged = output
        .lines()
        .all(|line| line.is_empty() || line.starts_with("* Unmerged path "));
    if files.is_empty() && only_unmerged {
        return output.to_string();
    }
    // Output with no file sections is not a diff — `git show` on a blob or tree
    // prints raw content under a small header. Never hand it through verbatim.
    if files.is_empty() {
        return "[diff withheld: git output did not contain a file diff]\n".to_string();
    }
    let paths: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let generated = rgitui_git::linguist_generated_paths(repo_path, &paths);
    for file in &mut files {
        file.generated = generated.contains(&file.path);
    }
    let preamble = safe_truncate(&preamble, MAX_DIFF_SIZE / 4);
    format!(
        "{preamble}{}",
        render_files(&files, MAX_DIFF_SIZE.saturating_sub(preamble.len()))
    )
}

/// Get list of branches.
fn execute_get_branch_list(repo_path: &Path, include_remote: bool) -> Result<String, String> {
    let mut args = vec!["branch"];

    if include_remote {
        args.push("-a");
    }

    let output = git_command()
        .args(&args)
        .current_dir(repo_path)
        .output()
        .map_err(|e| format!("Failed to run git branch: {}", e))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("git branch failed: {}", stderr));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);

    if stdout.is_empty() {
        return Ok("No branches found".to_string());
    }

    // Clean up output: remove leading whitespace and markers
    let branches: Vec<String> = stdout
        .lines()
        .map(|line| {
            let line = line.trim_start();
            // Remove current branch marker and worktree markers
            line.strip_prefix("* ")
                .or_else(|| line.strip_prefix("+ "))
                .unwrap_or(line)
                .to_string()
        })
        .collect();

    Ok(branches.join("\n"))
}

/// Get file tree structure.
fn execute_get_file_tree(
    repo_path: &Path,
    relative_path: &str,
    max_depth: usize,
) -> Result<String, String> {
    let base_path = if relative_path.is_empty() {
        repo_path.to_path_buf()
    } else {
        repo_path.join(relative_path)
    };

    // Security check: ensure path is within repo
    let canonical_repo = repo_path
        .canonicalize()
        .map_err(|e| format!("Failed to canonicalize repo path: {}", e))?;

    let canonical_base = base_path
        .canonicalize()
        .map_err(|_| format!("Path not found: {}", relative_path))?;

    let Ok(resolved) = canonical_base.strip_prefix(&canonical_repo) else {
        return Err(format!("Path outside repository: {}", relative_path));
    };
    if let Some(reason) = denied_path(&resolved.to_string_lossy()) {
        return Err(reason.message(relative_path));
    }

    let mut walk = TreeWalk {
        repo_root: canonical_repo,
        ignored: ignored_directories(repo_path),
        out: String::new(),
        truncated: false,
    };
    walk.descend(&canonical_base, "", 0, max_depth);

    if walk.truncated {
        walk.out
            .push_str("\n[file tree truncated -- narrow it with the path argument]\n");
    }
    Ok(walk.out)
}

/// Cap on one file-tree listing.
///
/// The walk used to build one unbounded `String` and only have it charged
/// against the generation budget afterwards, so a monorepo produced megabytes
/// in memory before anything trimmed it.
const MAX_TREE_BYTES: usize = 16_000;

/// The directories git ignores, repo-relative and without a trailing slash.
///
/// One `git ls-files` rather than a `check-ignore` per entry: the walk visits
/// every directory in the repository, and a subprocess each would cost far
/// more than the listing is worth. A hardcoded skip list caught `target` and
/// `node_modules` but walked `vendor`, `dist`, `build` and `venv` in full.
fn ignored_directories(repo_path: &Path) -> std::collections::HashSet<PathBuf> {
    let Ok(output) = git_command()
        .args([
            "ls-files",
            "--others",
            "--ignored",
            "--directory",
            "--exclude-standard",
        ])
        .current_dir(repo_path)
        .output()
    else {
        return std::collections::HashSet::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| PathBuf::from(line.trim_end_matches('/')))
        .collect()
}

/// Accumulates one file-tree listing, stopping at [`MAX_TREE_BYTES`].
struct TreeWalk {
    repo_root: PathBuf,
    ignored: std::collections::HashSet<PathBuf>,
    out: String,
    truncated: bool,
}

impl TreeWalk {
    /// Append one line, reporting whether there is room for another.
    fn push_line(&mut self, line: &str) -> bool {
        if self.out.len() + line.len() > MAX_TREE_BYTES {
            self.truncated = true;
            return false;
        }
        self.out.push_str(line);
        true
    }

    fn is_ignored(&self, path: &Path) -> bool {
        path.strip_prefix(&self.repo_root)
            .map(|relative| self.ignored.contains(relative))
            .unwrap_or(false)
    }

    fn descend(&mut self, path: &Path, prefix: &str, depth: usize, max_depth: usize) {
        if self.truncated {
            return;
        }
        if depth > max_depth {
            self.push_line(&format!("{prefix}...\n"));
            return;
        }

        let Ok(read_dir) = std::fs::read_dir(path) else {
            return;
        };
        let mut entries: Vec<_> = read_dir
            .filter_map(|entry| entry.ok())
            .filter(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
            .filter(|entry| !self.is_ignored(&entry.path()))
            .collect();
        entries.sort_by_key(|entry| {
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            // Directories first, then alphabetically.
            (!is_dir, entry.file_name())
        });

        for (index, entry) in entries.iter().enumerate() {
            let is_last = index == entries.len() - 1;
            let name = entry.file_name().to_string_lossy().to_string();
            let connector = if is_last { "└── " } else { "├── " };
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            let slash = if is_dir { "/" } else { "" };

            if !self.push_line(&format!("{prefix}{connector}{name}{slash}\n")) {
                return;
            }
            if is_dir && depth < max_depth {
                let extension = if is_last { "    " } else { "│   " };
                self.descend(
                    &entry.path(),
                    &format!("{prefix}{extension}"),
                    depth + 1,
                    max_depth,
                );
                if self.truncated {
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    // ── tool definitions ──────────────────────────────────────────

    #[test]
    fn test_tool_definitions_not_empty() {
        assert!(!anthropic_tool_definitions().is_empty());
        assert!(!openai_tool_definitions().is_empty());
        assert!(!gemini_tool_definitions()["function_declarations"]
            .as_array()
            .unwrap()
            .is_empty());
    }

    #[test]
    fn all_providers_expose_same_tool_names() {
        let anthropic_defs = anthropic_tool_definitions();
        let anthropic: Vec<&str> = anthropic_defs
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        let openai_defs = openai_tool_definitions();
        let openai: Vec<&str> = openai_defs
            .iter()
            .map(|t| t["function"]["name"].as_str().unwrap())
            .collect();
        let gemini_arr = gemini_tool_definitions();
        let gemini: Vec<&str> = gemini_arr["function_declarations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();

        assert_eq!(anthropic.len(), openai.len());
        assert_eq!(anthropic.len(), gemini.len());
        for name in &anthropic {
            assert!(openai.contains(name), "OpenAI missing tool: {}", name);
            assert!(gemini.contains(name), "Gemini missing tool: {}", name);
        }
    }

    // ── execute_get_file_content ──────────────────────────────────

    fn make_repo_with_file(content: &str) -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().unwrap();
        let file_path = dir.path().join("hello.txt");
        fs::write(&file_path, content).unwrap();
        let path = dir.path().to_path_buf();
        (dir, path)
    }

    #[test]
    fn file_content_reads_existing_file() {
        let (_dir, repo) = make_repo_with_file("hello world");
        let result = execute_get_file_content(&repo, "hello.txt");
        assert_eq!(result.unwrap(), "hello world");
    }

    #[test]
    fn file_content_err_on_missing_file() {
        let (_dir, repo) = make_repo_with_file("x");
        let result = execute_get_file_content(&repo, "does_not_exist.txt");
        assert!(result.is_err());
    }

    // ── the H4 sandbox ────────────────────────────────────────────

    /// The traversal check alone was not enough. `../.env` was correctly
    /// rejected while a plain `.env` was read and uploaded to the provider,
    /// with no consent step and nothing in the UI but "Reading .env".
    #[test]
    fn credentials_files_are_denied_by_name() {
        for path in [
            ".env",
            ".env.local",
            ".env.production",
            "app/.env",
            "config/credentials.yml",
            "secrets.yaml",
            "deploy/id_rsa",
            "certs/server.pem",
            "certs/server.key",
            "keys/bundle.p12",
            ".npmrc",
            ".netrc",
        ] {
            assert_eq!(
                denied_path(path),
                Some(DeniedReason::Credentials),
                "{path} was not denied"
            );
        }
    }

    #[test]
    fn git_internals_are_denied_at_any_depth_and_in_any_case() {
        for path in [
            ".git/config",
            ".git/hooks/pre-commit",
            "sub/.git/config",
            ".GIT/config",
            r".git\config",
        ] {
            assert_eq!(
                denied_path(path),
                Some(DeniedReason::GitInternals),
                "{path} was not denied"
            );
        }
    }

    #[test]
    fn ordinary_source_files_are_not_denied() {
        for path in [
            "src/main.rs",
            "crates/rgitui_ai/src/lib.rs",
            "README.md",
            "environment.rs",
            "docs/keyboard.md",
            "src/env_utils.rs",
        ] {
            assert_eq!(denied_path(path), None, "{path} was wrongly denied");
        }
    }

    #[test]
    fn a_denied_file_is_refused_before_it_is_ever_read() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join(".env"),
            "DATABASE_URL=postgres://user:pass@host/db",
        )
        .unwrap();
        let result = execute_get_file_content(dir.path(), ".env");
        let error = result.unwrap_err();
        assert!(error.contains("Refused"));
        // The refusal must not itself leak the content it refused to read.
        assert!(!error.contains("postgres://"));
    }

    /// The prompt withholds a staged secret; asking the tool for the staged
    /// diff must not hand it over instead.
    #[test]
    fn the_diff_tool_withholds_what_the_prompt_withholds() {
        let dir = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            assert!(git_command()
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git")
                .status
                .success());
        };
        git(&["init", "-q"]);
        fs::write(dir.path().join(".env"), "TOKEN=hunter2\n").unwrap();
        fs::write(dir.path().join("Cargo.lock"), "checksum = \"abc\"\n").unwrap();
        fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
        git(&["add", "-f", ".env", "Cargo.lock", "main.rs"]);

        let output = execute_get_diff(dir.path(), "staged", "").unwrap();
        assert!(!output.contains("hunter2"), "{output}");
        assert!(!output.contains("checksum"), "{output}");
        assert!(output.contains("[.env: 1 lines changed, content withheld]"));
        assert!(output.contains("+fn main() {}"));
    }

    #[test]
    fn the_diff_tool_refuses_blob_specs_and_keeps_commit_diffs_filtered() {
        let dir = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = git_command()
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).into_owned()
        };
        git(&["init", "-q"]);
        fs::write(dir.path().join(".env"), "TOKEN=hunter2\n").unwrap();
        fs::write(dir.path().join("Cargo.lock"), "checksum = \"abc\"\n").unwrap();
        fs::write(dir.path().join("main.rs"), "fn main() {}\n").unwrap();
        git(&["add", "-f", ".env", "Cargo.lock", "main.rs"]);
        git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "commit",
            "-q",
            "-m",
            "initial",
        ]);
        let commit = git(&["rev-parse", "HEAD"]).trim().to_string();
        let blob = git(&["rev-parse", "HEAD:.env"]).trim().to_string();

        for spec in [":.env", "HEAD:.env", blob.as_str()] {
            let error = execute_get_diff(dir.path(), "commit", spec).unwrap_err();
            assert!(!error.contains("hunter2"), "{error}");
            assert!(!error.contains("TOKEN"), "{error}");
        }

        // Even output that is not a file diff is withheld rather than passed on.
        let blob_output = filter_diff_output(dir.path(), "TOKEN=hunter2\nmore secret\n");
        assert!(!blob_output.contains("hunter2"), "{blob_output}");

        let output = execute_get_diff(dir.path(), "commit", &commit).unwrap();
        assert!(!output.contains("hunter2"), "{output}");
        assert!(!output.contains("checksum"), "{output}");
        assert!(output.contains("[.env: 1 lines changed, content withheld]"));
        assert!(output.contains("[Cargo.lock: 1 lines changed, lockfile, content omitted]"));
        assert!(output.contains("+fn main() {}"), "{output}");
    }

    fn run_git(dir: &Path, args: &[&str]) -> bool {
        git_command()
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .current_dir(dir)
            .output()
            .expect("git")
            .status
            .success()
    }

    /// A repository on `main` with a branch `side`, whose `.env` differ.
    fn repo_with_diverged_secrets() -> TempDir {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        let commit = |content: &str, message: &str| {
            fs::write(path.join(".env"), content).unwrap();
            assert!(run_git(path, &["add", "-f", "."]));
            assert!(run_git(path, &["commit", "-qm", message]));
        };
        assert!(run_git(path, &["init", "-q", "-b", "main"]));
        fs::write(path.join("a.txt"), "a\n").unwrap();
        commit("TOKEN=base\n", "base");
        assert!(run_git(path, &["checkout", "-qb", "side"]));
        commit("TOKEN=hunter2side\n", "side");
        assert!(run_git(path, &["checkout", "-q", "main"]));
        commit("TOKEN=hunter2main\n", "main");
        dir
    }

    #[test]
    fn a_conflicted_secret_is_withheld_from_the_diff_tool() {
        let dir = repo_with_diverged_secrets();
        let path = dir.path();
        assert!(!run_git(path, &["merge", "side"]), "the merge must stop");
        fs::write(path.join("a.txt"), "a\nb\n").unwrap();

        let output = execute_get_diff(path, "unstaged", "").unwrap();
        assert!(!output.contains("hunter2"), "{output}");
        assert!(output.contains("[.env: "), "{output}");
        assert!(output.contains("+b"), "{output}");

        // Resolved and committed, the merge is a combined diff as well.
        fs::write(path.join(".env"), "TOKEN=hunter2merged\n").unwrap();
        assert!(run_git(path, &["add", "-f", "."]));
        assert!(run_git(path, &["commit", "-qm", "merge side"]));
        let output = execute_get_diff(path, "commit", "HEAD").unwrap();
        assert!(!output.contains("hunter2"), "{output}");
        assert!(output.contains("merge side"), "{output}");
    }

    #[test]
    fn a_clean_merge_commit_still_shows_its_message() {
        let dir = repo_with_diverged_secrets();
        let path = dir.path();
        assert!(run_git(
            path,
            &["merge", "-q", "-s", "ours", "-m", "merge side", "side"]
        ));
        let output = execute_get_diff(path, "commit", "HEAD").unwrap();
        assert!(output.contains("merge side"), "{output}");
        assert!(output.contains("no file changes of its own"), "{output}");
    }

    #[test]
    fn git_configuration_cannot_hide_a_secret_from_the_filter() {
        let dir = repo_with_diverged_secrets();
        let path = dir.path();
        for (key, value) in [("color.ui", "always"), ("diff.noprefix", "true")] {
            assert!(run_git(path, &["config", key, value]));
        }
        fs::write(path.join(".env"), "TOKEN=hunter2new\n").unwrap();
        fs::write(path.join("a.txt"), "a\nb\n").unwrap();
        let output = execute_get_diff(path, "unstaged", "").unwrap();
        assert!(!output.contains("hunter2"), "{output}");
        assert!(output.contains("[.env: 2 lines changed"), "{output}");
        assert!(output.contains("+b"), "{output}");
    }

    /// Git shows a rename as one entry under the new name, which says nothing
    /// about what the old file held.
    #[test]
    fn a_secret_renamed_to_an_ordinary_name_is_still_withheld() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        assert!(run_git(path, &["init", "-q", "-b", "main"]));
        // Even with rename detection asked for in the configuration.
        assert!(run_git(path, &["config", "diff.renames", "copies"]));
        let shared = "A=1\nB=2\nC=3\nD=4\nE=5\nF=6\n";
        fs::write(path.join(".env"), format!("TOKEN=hunter2\n{shared}")).unwrap();
        assert!(run_git(path, &["add", "-f", "."]));
        assert!(run_git(path, &["commit", "-qm", "base"]));
        assert!(run_git(path, &["mv", ".env", "settings.txt"]));
        fs::write(path.join("settings.txt"), format!("TOKEN=none\n{shared}")).unwrap();
        assert!(run_git(path, &["add", "."]));

        let staged = execute_get_diff(path, "staged", "").unwrap();
        assert!(!staged.contains("hunter2"), "{staged}");
        assert!(staged.contains("[.env: "), "{staged}");
        assert!(staged.contains("+TOKEN=none"), "{staged}");

        assert!(run_git(path, &["commit", "-qm", "rename"]));
        let commit = execute_get_diff(path, "commit", "HEAD").unwrap();
        assert!(!commit.contains("hunter2"), "{commit}");
    }

    /// The whole file shows up as added under its new name, secrets included.
    #[test]
    fn a_secret_that_only_changed_its_name_is_withheld_under_the_new_one() {
        let dir = TempDir::new().unwrap();
        let path = dir.path();
        assert!(run_git(path, &["init", "-q", "-b", "main"]));
        fs::write(path.join(".env"), "TOKEN=hunter2\n").unwrap();
        fs::write(path.join("notes.txt"), "old\n").unwrap();
        assert!(run_git(path, &["add", "-f", "."]));
        assert!(run_git(path, &["commit", "-qm", "base"]));
        assert!(run_git(path, &["mv", ".env", "settings.txt"]));
        fs::write(path.join("notes.txt"), "new words\n").unwrap();
        assert!(run_git(path, &["add", "."]));

        let staged = execute_get_diff(path, "staged", "").unwrap();
        let files =
            rgitui_git::compute_prompt_diff(path, rgitui_git::PromptDiffBase::Head).unwrap();
        let prompt = render_files(&files, 40_000);
        assert!(run_git(path, &["commit", "-qm", "rename"]));
        let commit = execute_get_diff(path, "commit", "HEAD").unwrap();
        for shown in [staged, prompt, commit] {
            assert!(!shown.contains("hunter2"), "{shown}");
            assert!(shown.contains("[settings.txt: 1 lines changed, content withheld]"));
            assert!(shown.contains("+new words"), "{shown}");
        }
    }

    #[test]
    fn a_staged_diff_with_only_conflicts_names_them() {
        let dir = repo_with_diverged_secrets();
        let path = dir.path();
        assert!(!run_git(path, &["merge", "side"]), "the merge must stop");
        let output = execute_get_diff(path, "staged", "").unwrap();
        assert!(output.contains("* Unmerged path .env"), "{output}");
        assert!(!output.contains("hunter2"), "{output}");
    }

    /// A symlink committed to the repository can point at a file the
    /// repository ignores, typically where a local secret lives. The name
    /// check sees only the innocent link name, so the resolved target has to
    /// be checked against the ignore rules too.
    #[cfg(unix)]
    #[test]
    fn a_tracked_symlink_to_a_git_ignored_file_is_refused() {
        let dir = TempDir::new().unwrap();
        let git = |args: &[&str]| {
            let output = git_command()
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&["init", "-q"]);
        fs::write(dir.path().join(".gitignore"), "local-secret.txt\n").unwrap();
        fs::write(
            dir.path().join("local-secret.txt"),
            "TOKEN=super-secret-value\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("local-secret.txt", dir.path().join("tracked-link")).unwrap();
        git(&["add", ".gitignore", "tracked-link"]);

        let error = execute_get_file_content(dir.path(), "tracked-link").unwrap_err();
        assert!(error.contains("Refused"), "{error}");
        assert!(error.contains("git-ignored"), "{error}");
        assert!(!error.contains("super-secret-value"), "{error}");
    }

    #[test]
    fn non_utf8_content_is_reported_as_such_rather_than_as_an_io_error() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("blob.bin"), [0xff, 0xfe, 0x00, 0x01]).unwrap();
        let error = execute_get_file_content(dir.path(), "blob.bin").unwrap_err();
        assert!(error.contains("not a UTF-8 text file"));
    }

    // ── tool output budget ────────────────────────────────────────

    #[test]
    fn the_budget_passes_small_outputs_through_untouched() {
        let mut budget = ToolBudget::new();
        assert_eq!(budget.charge("hello".into()), "hello");
        assert_eq!(budget.remaining(), MAX_TOOL_OUTPUT_BUDGET - 5);
    }

    #[test]
    fn the_budget_truncates_once_it_is_spent_and_says_so() {
        let mut budget = ToolBudget::new();
        let big = format!("{}\ntail", "x".repeat(MAX_TOOL_OUTPUT_BUDGET));
        let charged = budget.charge(big);
        assert!(charged.contains("[tool output truncated"));
        assert_eq!(budget.remaining(), 0);

        // Repeated `get_diff` calls can no longer add 100 KB apiece on top
        // of the base prompt.
        let next = budget.charge("more output".into());
        assert!(next.contains("budget exhausted"));
    }

    /// A truncation marker in a result invites the model to ask for the same
    /// thing again. Answering twice spent the budget on two copies of one
    /// diff and cost a round trip that taught the model nothing.
    #[test]
    fn asking_for_the_same_thing_twice_is_answered_from_the_first_call() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("hello.txt"), "hello world").unwrap();
        let call = ToolCall {
            id: "1".into(),
            name: TOOL_GET_FILE_CONTENT.into(),
            arguments: serde_json::json!({ "path": "hello.txt" }),
        };
        let mut budget = ToolBudget::new();

        let first = execute_tool_within(&call, dir.path(), &mut budget);
        assert_eq!(first.result.unwrap(), "hello world");
        let spent = MAX_TOOL_OUTPUT_BUDGET - budget.remaining();

        let repeat = execute_tool_within(&call, dir.path(), &mut budget);
        assert!(repeat.result.unwrap().contains("already called this tool"));
        assert_eq!(
            MAX_TOOL_OUTPUT_BUDGET - budget.remaining(),
            spent,
            "a repeat was charged for output it did not produce"
        );
    }

    #[test]
    fn different_arguments_to_one_tool_are_not_treated_as_a_repeat() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "first").unwrap();
        fs::write(dir.path().join("b.txt"), "second").unwrap();
        let mut budget = ToolBudget::new();

        for (path, expected) in [("a.txt", "first"), ("b.txt", "second")] {
            let call = ToolCall {
                id: path.into(),
                name: TOOL_GET_FILE_CONTENT.into(),
                arguments: serde_json::json!({ "path": path }),
            };
            let result = execute_tool_within(&call, dir.path(), &mut budget);
            assert_eq!(result.result.unwrap(), expected);
        }
    }

    #[test]
    fn a_charged_execution_reports_the_call_id_it_was_given() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "body").unwrap();
        let call = ToolCall {
            id: "call-1".into(),
            name: TOOL_GET_FILE_CONTENT.into(),
            arguments: serde_json::json!({ "path": "a.txt" }),
        };
        let mut budget = ToolBudget::new();
        let result = execute_tool_within(&call, dir.path(), &mut budget);
        assert_eq!(result.call_id, "call-1");
        assert_eq!(result.result.unwrap(), "body");
    }

    #[test]
    fn file_content_rejects_path_traversal() {
        let (_dir, repo) = make_repo_with_file("x");
        // Create a file outside the repo dir so canonicalize works
        let outer = TempDir::new().unwrap();
        let outer_file = outer.path().join("secret.txt");
        fs::write(&outer_file, "secret").unwrap();
        let traversal = format!("../../{}", outer_file.display());
        let result = execute_get_file_content(&repo, &traversal);
        assert!(result.is_err());
    }

    // ── execute_get_file_tree ─────────────────────────────────────

    #[test]
    fn file_tree_lists_files_at_root() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("a.txt"), "").unwrap();
        fs::write(dir.path().join("b.rs"), "").unwrap();
        let result = execute_get_file_tree(dir.path(), "", 1).unwrap();
        assert!(result.contains("a.txt"));
        assert!(result.contains("b.rs"));
    }

    #[test]
    fn file_tree_respects_max_depth() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("sub");
        fs::create_dir(&sub).unwrap();
        let subsub = sub.join("deep");
        fs::create_dir(&subsub).unwrap();
        fs::write(subsub.join("deep.txt"), "").unwrap();
        // max_depth=0: should show sub/ but not its contents
        let result = execute_get_file_tree(dir.path(), "", 0).unwrap();
        assert!(result.contains("sub/"));
        assert!(!result.contains("deep.txt"));
    }

    #[test]
    fn file_tree_skips_hidden_files() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".hidden"), "").unwrap();
        fs::write(dir.path().join("visible.txt"), "").unwrap();
        let result = execute_get_file_tree(dir.path(), "", 1).unwrap();
        assert!(!result.contains(".hidden"));
        assert!(result.contains("visible.txt"));
    }

    /// The skip list used to be four hardcoded names, so `vendor`, `dist`,
    /// `build` and `venv` were walked and emitted in full. What the repository
    /// actually ignores is what git says it ignores.
    #[test]
    fn file_tree_skips_whatever_the_repository_ignores() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join(".gitignore"), "vendor/\n").unwrap();
        let vendored = dir.path().join("vendor");
        fs::create_dir(&vendored).unwrap();
        fs::write(vendored.join("artifact"), "").unwrap();
        fs::write(dir.path().join("src.rs"), "").unwrap();
        assert!(git_command()
            .args(["init"])
            .current_dir(dir.path())
            .output()
            .expect("git init")
            .status
            .success());

        let result = execute_get_file_tree(dir.path(), "", 2).unwrap();
        assert!(!result.contains("artifact"), "{result}");
        assert!(result.contains("src.rs"), "{result}");
    }

    /// The walk built one unbounded string and was only charged against the
    /// generation budget afterwards, so a large tree was materialised in full
    /// before anything trimmed it.
    #[test]
    fn a_large_file_tree_stops_at_its_own_cap() {
        let dir = TempDir::new().unwrap();
        for index in 0..4_000 {
            fs::write(dir.path().join(format!("file_{index:04}.txt")), "").unwrap();
        }
        let result = execute_get_file_tree(dir.path(), "", 1).unwrap();
        assert!(result.len() < MAX_TREE_BYTES * 2, "{}", result.len());
        assert!(result.contains("file tree truncated"));
    }

    #[test]
    fn file_tree_does_not_list_git_internals() {
        let dir = TempDir::new().unwrap();
        assert!(run_git(dir.path(), &["init", "-q"]));
        for path in [".git", ".git/refs", "./.git"] {
            let error = execute_get_file_tree(dir.path(), path, 2).unwrap_err();
            assert!(error.contains("Refused"), "{path}: {error}");
        }
    }

    #[test]
    fn file_tree_rejects_path_outside_repo() {
        let dir = TempDir::new().unwrap();
        let result = execute_get_file_tree(dir.path(), "../..", 1);
        assert!(result.is_err());
    }

    // ── execute_tool dispatch ─────────────────────────────────────

    #[test]
    fn execute_tool_unknown_returns_err() {
        let dir = TempDir::new().unwrap();
        let call = ToolCall {
            id: "1".into(),
            name: "nonexistent_tool".into(),
            arguments: serde_json::json!({}),
        };
        let result = execute_tool(&call, dir.path());
        assert!(result.result.is_err());
        assert!(result.result.unwrap_err().contains("Unknown tool"));
    }

    #[test]
    fn execute_tool_get_file_content_roundtrip() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("notes.txt"), "test content").unwrap();
        let call = ToolCall {
            id: "42".into(),
            name: TOOL_GET_FILE_CONTENT.into(),
            arguments: serde_json::json!({ "path": "notes.txt" }),
        };
        let result = execute_tool(&call, dir.path());
        assert_eq!(result.call_id, "42");
        assert_eq!(result.result.unwrap(), "test content");
    }

    #[test]
    fn execute_tool_get_file_tree_roundtrip() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("main.rs"), "fn main() {}").unwrap();
        let call = ToolCall {
            id: "7".into(),
            name: TOOL_GET_FILE_TREE.into(),
            arguments: serde_json::json!({ "path": "", "max_depth": 1 }),
        };
        let result = execute_tool(&call, dir.path());
        assert!(result.result.is_ok());
        assert!(result.result.unwrap().contains("main.rs"));
    }

    // ── build_tree: unreadable dir doesn't panic ──────────────────

    #[test]
    fn file_tree_on_nonexistent_subpath_returns_err() {
        let dir = TempDir::new().unwrap();
        let result = execute_get_file_tree(dir.path(), "no_such_dir", 1);
        assert!(result.is_err());
    }
}
