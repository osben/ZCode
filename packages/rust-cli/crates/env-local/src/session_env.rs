//! Fork (specs/fork-rust-official-auth-plugins.md, E1): the local [`Commands`] with a per-session env overlay.
//!
//! The executor already takes env overrides next to a request ([`LocalEnvironment::start_command_with_env`]); this
//! decorator fills them from a [`SessionCommandEnv`] for the foreground and background commands of a session (the Bash
//! tool and the user's own shell commands), as Node's execution-port wrapper does. Hook commands, sockets and
//! commands with no session are left alone, like Node's `base: "empty"` requests.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::stream::{BoxStream, StreamExt};
use rust_cli_kernel_api::env::{
    CommandEvent, CommandKind, EnvError, OperationContext, Origin, StartCommand, WorkspaceRef,
};
use rust_cli_kernel_api::env_command::EnvOverrides;
use rust_cli_kernel_api::ids::{OperationId, SessionId};
use rust_cli_kernel_api::machine::{Commands, SessionCommandEnv};

use crate::LocalEnvironment;

/// [`LocalEnvironment`]'s commands, with the session overlay of `source`.
pub struct SessionEnvCommands {
    inner: Arc<LocalEnvironment>,
    source: Arc<dyn SessionCommandEnv>,
}

impl SessionEnvCommands {
    pub fn new(inner: Arc<LocalEnvironment>, source: Arc<dyn SessionCommandEnv>) -> Self {
        Self { inner, source }
    }

    /// The session whose commands get the overlay: a foreground or background command with a session origin.
    fn session_of<'a>(
        context: &'a OperationContext,
        request: &StartCommand,
    ) -> Option<&'a SessionId> {
        if !matches!(
            request.kind,
            CommandKind::Foreground { .. } | CommandKind::Background { .. }
        ) {
            return None;
        }
        match &context.origin {
            Origin::Agent { session, .. } => Some(session),
            Origin::User { session } => session.as_ref(),
        }
    }
}

#[async_trait]
impl Commands for SessionEnvCommands {
    async fn start_command(
        &self,
        workspace: &WorkspaceRef,
        context: OperationContext,
        request: StartCommand,
    ) -> Result<BoxStream<'static, Result<CommandEvent, EnvError>>, EnvError> {
        let Some(session) = Self::session_of(&context, &request) else {
            return self.inner.start_command(workspace, context, request).await;
        };
        let Some(overlay) = self.source.env_for(session).await else {
            return self.inner.start_command(workspace, context, request).await;
        };
        let overrides: EnvOverrides = overlay
            .into_iter()
            .map(|(name, value)| (name, Some(value)))
            .collect();
        self.inner
            .start_command_with_env(context, request, &overrides)
            .await
    }

    fn watch_command(
        &self,
        operation: OperationId,
        cursor: u64,
    ) -> BoxStream<'static, Result<CommandEvent, EnvError>> {
        self.inner.watch_command(operation, cursor).boxed()
    }

    async fn cancel(&self, operation: OperationId) -> Result<(), EnvError> {
        self.inner.cancel(operation).await
    }

    async fn close_session(&self, session: &SessionId, forget: bool) -> Result<(), EnvError> {
        // `/clear` and `/resume` close with `forget = false` and keep the session's background commands running: their
        // endpoint token must keep working, so it is released only when the session is really gone.
        if forget {
            self.source.release(session).await;
        }
        self.inner.close_session(session, forget).await
    }
}

#[cfg(test)]
#[path = "session_env_tests.rs"]
mod tests;
