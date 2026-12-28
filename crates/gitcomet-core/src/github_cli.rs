//! Repositories of the signed-in GitHub user, listed by the GitHub CLI.
//!
//! `gh` keeps the login. Nothing here reads, stores or logs a token.
use crate::process::{background_command, probe_output_with_limit};
use crate::services::CancellationToken;
use serde::Deserialize;
use std::io;
use std::process::{Command, Output};
use std::time::Duration;
use thiserror::Error;

/// A full listing takes ten API pages.
const LIST_TIMEOUT: Duration = Duration::from_secs(45);
/// Well above what a thousand repositories take.
const LIST_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;
/// The exit code `gh` documents for a command that needs a login.
const EXIT_AUTHENTICATION_REQUIRED: i32 = 4;
const MAX_DETAIL_CHARS: usize = 300;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "UPPERCASE")]
pub enum GitHubVisibility {
    Public,
    Private,
    Internal,
    #[serde(other)]
    Unknown,
}

impl GitHubVisibility {
    pub fn label(self) -> &'static str {
        match self {
            Self::Public => "Public",
            Self::Private => "Private",
            Self::Internal => "Internal",
            Self::Unknown => "Unknown visibility",
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GitHubRepository {
    /// `owner/repo`.
    pub name_with_owner: String,
    pub url: String,
    pub visibility: GitHubVisibility,
}

#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum GitHubCliError {
    #[error("GitHub CLI (gh) was not found. Install it to pick from your repositories.")]
    NotInstalled,
    #[error("GitHub CLI is not signed in. Run gh auth login in a terminal, then refresh.")]
    NotAuthenticated,
    #[error("GitHub CLI did not answer in time.")]
    TimedOut,
    #[error("Could not list GitHub repositories: {0}")]
    Failed(String),
}

/// Lists the signed-in user's repositories. Blocks until `gh` exits, the time
/// limit passes or `cancellation` is set, so call it off the UI thread.
pub fn list_repositories(
    cancellation: &CancellationToken,
) -> Result<Vec<GitHubRepository>, GitHubCliError> {
    run_list(list_command("gh"), LIST_TIMEOUT, cancellation)
}

fn list_command(program: &str) -> Command {
    let mut command = background_command(program);
    command
        .args(["repo", "list", "--limit", "1000"])
        .args(["--json", "nameWithOwner,url,visibility"])
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        // These colour the JSON or add request traces to stderr.
        .env_remove("GH_FORCE_TTY")
        .env_remove("CLICOLOR_FORCE")
        .env_remove("GH_DEBUG")
        .env_remove("DEBUG");
    command
}

fn run_list(
    command: Command,
    timeout: Duration,
    cancellation: &CancellationToken,
) -> Result<Vec<GitHubRepository>, GitHubCliError> {
    match probe_output_with_limit(command, timeout, LIST_OUTPUT_LIMIT, cancellation) {
        Ok(output) => parse_output(&output),
        Err(error) => Err(match error.kind() {
            io::ErrorKind::NotFound => GitHubCliError::NotInstalled,
            io::ErrorKind::TimedOut => GitHubCliError::TimedOut,
            _ => GitHubCliError::Failed(error.to_string()),
        }),
    }
}

fn parse_output(output: &Output) -> Result<Vec<GitHubRepository>, GitHubCliError> {
    if output.status.success() {
        return serde_json::from_slice(&output.stdout)
            .map_err(|_| GitHubCliError::Failed("gh returned an unexpected response.".into()));
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // A rejected token exits with 1 and only says so in the message.
    if output.status.code() == Some(EXIT_AUTHENTICATION_REQUIRED)
        || stderr.contains("gh auth login")
        || stderr.contains("HTTP 401")
    {
        return Err(GitHubCliError::NotAuthenticated);
    }
    let detail = stderr
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(MAX_DETAIL_CHARS).collect())
        .unwrap_or_else(|| format!("gh stopped with {}.", output.status));
    Err(GitHubCliError::Failed(detail))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::ExitStatus;

    #[cfg(unix)]
    fn exit_status(code: i32) -> ExitStatus {
        use std::os::unix::process::ExitStatusExt as _;
        ExitStatus::from_raw(code << 8)
    }

    #[cfg(windows)]
    fn exit_status(code: i32) -> ExitStatus {
        use std::os::windows::process::ExitStatusExt as _;
        ExitStatus::from_raw(code as u32)
    }

    fn parse(
        code: i32,
        stdout: &str,
        stderr: &str,
    ) -> Result<Vec<GitHubRepository>, GitHubCliError> {
        parse_output(&Output {
            status: exit_status(code),
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn reads_name_url_and_visibility() {
        let repositories = parse(
            0,
            r#"[
                {"nameWithOwner":"example-user/example-repo","url":"https://github.com/example-user/example-repo","visibility":"PUBLIC"},
                {"nameWithOwner":"example-user/secret-repo","url":"https://github.com/example-user/secret-repo","visibility":"PRIVATE"},
                {"nameWithOwner":"example-org/tools","url":"https://github.com/example-org/tools","visibility":"INTERNAL"},
                {"nameWithOwner":"example-org/later","url":"https://github.com/example-org/later","visibility":"NEW_KIND"}
            ]"#,
            "",
        )
        .unwrap();
        assert_eq!(repositories[0].name_with_owner, "example-user/example-repo");
        assert_eq!(
            repositories[0].url,
            "https://github.com/example-user/example-repo"
        );
        assert_eq!(
            repositories
                .iter()
                .map(|repository| repository.visibility)
                .collect::<Vec<_>>(),
            [
                GitHubVisibility::Public,
                GitHubVisibility::Private,
                GitHubVisibility::Internal,
                GitHubVisibility::Unknown,
            ]
        );
    }

    #[test]
    fn an_account_without_repositories_is_not_an_error() {
        assert_eq!(parse(0, "[]\n", ""), Ok(Vec::new()));
    }

    #[test]
    fn unreadable_output_is_a_failure() {
        for stdout in ["", "not json", r#"[{"url":"https://github.com/a/b"}]"#] {
            assert!(
                matches!(parse(0, stdout, ""), Err(GitHubCliError::Failed(_))),
                "{stdout:?}"
            );
        }
    }

    #[test]
    fn a_missing_or_rejected_login_asks_to_sign_in() {
        for (code, stderr) in [
            (4, ""),
            (
                4,
                "To get started with GitHub CLI, please run:  gh auth login\n",
            ),
            (
                1,
                "HTTP 401: Bad credentials (https://api.github.com/graphql)\n",
            ),
        ] {
            let error = parse(code, "", stderr).unwrap_err();
            assert_eq!(error, GitHubCliError::NotAuthenticated, "{stderr:?}");
            assert!(error.to_string().contains("gh auth login"));
        }
    }

    #[test]
    fn other_failures_keep_the_first_message_line() {
        assert_eq!(
            parse(1, "", "\nerror connecting to api.github.com\ncheck it\n"),
            Err(GitHubCliError::Failed(
                "error connecting to api.github.com".into()
            ))
        );
        assert!(matches!(
            parse(1, "", ""),
            Err(GitHubCliError::Failed(detail)) if !detail.is_empty()
        ));
    }

    #[test]
    fn a_missing_program_is_reported_as_not_installed() {
        assert_eq!(
            run_list(
                list_command("gitcomet-test-missing-gh"),
                LIST_TIMEOUT,
                &CancellationToken::new(),
            ),
            Err(GitHubCliError::NotInstalled)
        );
    }

    #[test]
    fn the_command_requests_only_the_listing() {
        let command = list_command("gh");
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            [
                "repo",
                "list",
                "--limit",
                "1000",
                "--json",
                "nameWithOwner,url,visibility"
            ]
        );
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Command {
        let mut command = background_command("sh");
        command.args(["-c", script]);
        command
    }

    #[cfg(unix)]
    #[test]
    fn a_hanging_program_runs_into_the_time_limit() {
        assert_eq!(
            run_list(
                shell("sleep 30"),
                Duration::from_millis(100),
                &CancellationToken::new(),
            ),
            Err(GitHubCliError::TimedOut)
        );
    }

    /// Diagnostic probes keep 64 KiB, which a long listing exceeds.
    #[cfg(unix)]
    #[test]
    fn a_thousand_repositories_are_read_completely() {
        let script = r#"
            printf '['
            i=1
            while [ $i -le 1000 ]; do
                [ $i -gt 1 ] && printf ','
                printf '{"nameWithOwner":"example-user/example-repo-%s","url":"https://github.com/example-user/example-repo-%s","visibility":"PRIVATE"}' $i $i
                i=$((i + 1))
            done
            printf ']'
        "#;
        let repositories =
            run_list(shell(script), LIST_TIMEOUT, &CancellationToken::new()).unwrap();
        assert_eq!(repositories.len(), 1000);
        assert_eq!(
            repositories[999].name_with_owner,
            "example-user/example-repo-1000"
        );
    }
}
