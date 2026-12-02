//! 一次失败之后：按处置表的动作决定等多久再发、走 G，还是把错误交给调用方（docs/specs/rust-cli/provider-errors.md §2.4、
//! §3.2、§4，修复线 F113）。响应头之前（P0）与交出边界之前（P1）共用这一处；计数都在 [`Connect`]，每个只由这里改。

use std::time::Duration;

use crate::admission::AttemptSignal;
use rust_cli_kernel_api::model::{ModelError, ModelNotice};
use rust_cli_kernel_api::provider::EndpointQuery;
use rust_cli_net::retry::jitter;

use super::{
    Connect, MAX_OVERLOADED_BEFORE_FALLBACK, REPEATED_OVERLOAD, millis, stops_on_repeated_overload,
};
use crate::errors::dispose::{Action, Exhausted, Phase, dispose};
use crate::errors::{Class, Verdict};
use crate::trace::tape::{End, Tape, end};

/// 账号或套餐的并发上限最多重试这么多次（D5 暂定）。
const CAPACITY_RETRIES: u32 = 2;

/// Fork (slice 3 layer B): a request renews its expired ticket at most this many times. A provider that keeps refusing
/// the renewed ticket ends the request with the refusal; the renewals never spend the retry budget, so this is their bound.
const MAX_TICKET_RENEWALS: u32 = 3;

/// 交出边界之前的截断最多重试这么多次，之后走 G（provider-errors.md D17 暂定）。
const TRUNCATION_RETRIES: u32 = 1;

impl Connect {
    /// 一次失败：要重发时返回重试通知与等待时长（这次发送的模型轨迹记 `Failed` 带等待）；否则返回给调用方的错误。
    /// 凭据被拒、端点可续期时先续期（只换凭据与 Provider header；请求体已按原端点编码，不再改）。
    pub(super) async fn fail(
        mut self: Box<Self>,
        verdict: Verdict,
        phase: Phase,
        tape: Option<Tape>,
    ) -> Result<(ModelNotice, Box<Self>, Duration), ModelError> {
        // 失败的尝试在重试等待之前结算：退避不占名额（Node `retry_scheduled` 的映射）。
        let retry_after_ms = verdict.retry_after.map(millis);
        self.settle_attempt(AttemptSignal::of_failure(&verdict.error, retry_after_ms));
        // Fork (slice 3 layer B, Node `retryExpired`): a refusal of the run's expired ticket, before anything was handed
        // out. The attempt waits for the ticket's renewal and resends at once; the retry budget is not spent.
        // Only an attempt that names its ticket can renew it: without the header there is no ticket to ask for.
        if phase == Phase::Head
            && let Some(source) = self.ticket.clone()
            && let Some(refused) = self.refused_ticket()
            && source
                .0
                .refused_as_expired(&self.selection.provider, &verdict.error)
        {
            if self.renewals >= MAX_TICKET_RENEWALS {
                end(tape, End::Failed(verdict.error.clone(), None));
                return Err(verdict.error);
            }
            return self.renew_ticket(source, refused, verdict, tape).await;
        }
        let renew = verdict.class == Class::AuthRejected && self.endpoint.renewable;
        // Fork (specs/fork-rust-chatgpt-plan.md rule 10): one renewal per request, like Node `AccountRequestRetry`.
        // A token the Host just refreshed and the server still rejects will not get better; renewing again would only
        // force more refreshes of the same account.
        if renew && self.renewed {
            end(tape, End::Failed(verdict.error.clone(), None));
            return Err(verdict.error);
        }
        let delay = match self.delay_for(&verdict, phase) {
            Ok(delay) => {
                end(
                    tape,
                    End::Failed(verdict.error.clone(), Some(millis(delay))),
                );
                delay
            }
            Err(error) => {
                end(tape, End::Failed(verdict.error, None));
                return Err(error);
            }
        };
        if renew {
            self.renewed = true;
            // 每请求取的凭据被拒：带上被拒的端点再取一次（401 时刷新凭据再重试）。
            let renewed = self.route.endpoints.endpoint(EndpointQuery {
                selection: &self.selection,
                rejected: Some(&self.endpoint),
                output_limit: self.output_limit,
                session: self.session.as_ref(),
                ticket: self.ticket.as_ref(),
            });
            match self.cancel.run_until_cancelled(renewed).await {
                None => return Err(ModelError::Cancelled),
                Some(Err(error)) => return Err(error),
                Some(Ok(endpoint)) => {
                    self.endpoint.credential = endpoint.credential;
                    self.endpoint.headers = endpoint.headers;
                    self.endpoint_fresh = true;
                }
            }
        }
        let delay_ms = millis(delay);
        let max_retries = self.route.options.retry.max_retries;
        // 带会话的 `model.retry`（warn）由 query 从重试通知记；这里是所有调用方的细节（logging.md §4）。
        tracing::debug!(
            event = "model.attempt.failed",
            model = %self.selection.model,
            attempt = self.attempt,
            max_retries,
            delay_ms,
            phase = ?phase,
            class = ?verdict.class,
            error = %verdict.error,
            "model request failed; retrying"
        );
        let notice = ModelNotice::Retrying {
            attempt: self.attempt,
            max_retries,
            delay_ms,
            error: verdict.error,
        };
        self.attempt += 1;
        self.notified = true;
        Ok((notice, self, delay))
    }

    /// The model-io ordinal of the next send: the retries plus the sends that spend no retry budget (ticket renewals and
    /// the reasoning replay repair), so it stays unique per send.
    pub(super) fn send_ordinal(&self) -> u32 {
        self.attempt + self.renewals + u32::from(self.replay_repaired)
    }

    /// Fork (specs/fork-rust-responses-reasoning-replay.md rules 12 and 13): the server rejected the replayed
    /// reasoning ciphertext. The request is resent at once with `body` (the encoded body without its reasoning items),
    /// once per request and without spending the retry budget; the removed ids are left out of later requests. A second
    /// rejection goes through [`Connect::fail`] like any 400.
    pub(super) fn resend_without_reasoning(
        mut self: Box<Self>,
        body: Vec<u8>,
        ids: Vec<String>,
        verdict: Verdict,
        tape: Option<Tape>,
    ) -> (ModelNotice, Box<Self>) {
        self.settle_attempt(AttemptSignal::of_failure(&verdict.error, None));
        end(tape, End::Failed(verdict.error.clone(), Some(0)));
        let send = self.send_ordinal();
        self.encoded.body = body.into();
        self.replay_repaired = true;
        let removed = ids.len();
        self.route.rejected_reasoning.remember(ids);
        let max_retries = self.route.options.retry.max_retries;
        tracing::warn!(
            event = "model.attempt.failed",
            model = %self.selection.model,
            attempt = send,
            max_retries,
            delay_ms = 0_u64,
            error = %verdict.error,
            removed,
            "replayed reasoning was rejected; resending without it"
        );
        let notice = ModelNotice::Retrying {
            attempt: self.attempt,
            max_retries,
            delay_ms: 0,
            error: verdict.error,
        };
        self.notified = true;
        (notice, self)
    }

    /// The ticket the attempt was sent on, as its endpoint named it. None when the header is absent or empty: an empty
    /// id is not a ticket the Host issued, so it is never asked to renew.
    fn refused_ticket(&self) -> Option<String> {
        super::ticket_of(&self.endpoint)
    }

    /// Fork (slice 3 layer B): renews the run's expired ticket, then re-resolves the endpoint on the renewed ticket. The
    /// notice keeps the attempt number and has no delay; the wait itself is the run's (`waiting_ticket`), not a retry.
    async fn renew_ticket(
        mut self: Box<Self>,
        source: rust_cli_kernel_api::off_peak_ticket::TicketSource,
        refused: String,
        verdict: Verdict,
        tape: Option<Tape>,
    ) -> Result<(ModelNotice, Box<Self>, Duration), ModelError> {
        // The refused send is resent at once after the renewal (`Duration::ZERO` below), so its end carries that zero
        // delay, as the silent resend of an idle stream does (`End::Failed`: `Some(ms)` when a resend follows).
        end(tape, End::Failed(verdict.error.clone(), Some(0)));
        let waited = self
            .cancel
            .run_until_cancelled(source.0.expired(&refused))
            .await;
        match waited {
            None => return Err(ModelError::Cancelled),
            Some(Err(error)) => return Err(error),
            Some(Ok(())) => {}
        }
        let renewed = self.route.endpoints.endpoint(EndpointQuery {
            selection: &self.selection,
            rejected: None,
            output_limit: self.output_limit,
            session: self.session.as_ref(),
            ticket: Some(&source),
        });
        match self.cancel.run_until_cancelled(renewed).await {
            None => return Err(ModelError::Cancelled),
            Some(Err(error)) => return Err(error),
            Some(Ok(endpoint)) => {
                self.endpoint.credential = endpoint.credential;
                self.endpoint.headers = endpoint.headers;
                self.endpoint_fresh = true;
            }
        }
        // The refused send's model-io ordinal (`attempt + renewals`, before this renewal counts).
        let send = self.send_ordinal();
        self.renewals += 1;
        let max_retries = self.route.options.retry.max_retries;
        // The renewal is a send with no backoff and no spent budget: the debug event is the only trace of it. The ticket
        // id is not logged: the off-peak ticket header is a secret header, redacted in traces.
        tracing::debug!(
            event = "model.attempt.failed",
            model = %self.selection.model,
            attempt = send,
            max_retries,
            delay_ms = 0_u64,
            phase = ?Phase::Head,
            class = ?verdict.class,
            error = %verdict.error,
            renewal = self.renewals,
            "model request refused as expired; its ticket was renewed"
        );
        let notice = ModelNotice::Retrying {
            attempt: self.attempt,
            max_retries,
            delay_ms: 0,
            error: verdict.error,
        };
        self.notified = true;
        Ok((notice, self, Duration::ZERO))
    }

    /// 处置表的动作换成等待时长；不再重发时是给调用方的错误（换 fallback、连续过载、不可重试或到了上限）。
    fn delay_for(&mut self, verdict: &Verdict, phase: Phase) -> Result<Duration, ModelError> {
        let failed = || verdict.error.clone();
        let action = dispose(
            verdict.class,
            phase,
            self.overload_retry,
            verdict.should_retry,
        );
        let delay = match action {
            Action::Fail => None,
            Action::Resend => self.resend(),
            Action::Retry { exhausted } => self.backoff(verdict).or_else(|| match exhausted {
                Exhausted::Resend => self.resend(),
                Exhausted::Fail => None,
            }),
            Action::Capacity => {
                self.capacity += 1;
                if self.capacity > CAPACITY_RETRIES {
                    None
                } else {
                    self.backoff(verdict)
                }
            }
            Action::Truncation => {
                self.truncations += 1;
                if self.truncations > TRUNCATION_RETRIES {
                    self.resend()
                } else {
                    self.backoff(verdict).or_else(|| self.resend())
                }
            }
            Action::Overload => {
                self.overloaded += 1;
                if self.overloaded >= MAX_OVERLOADED_BEFORE_FALLBACK {
                    if let Some(fallback) = self.fallback.take() {
                        return Err(ModelError::FallbackTriggered {
                            original_model: self.selection.model.clone(),
                            fallback_model: fallback,
                        });
                    }
                    match phase {
                        // 修 bug（F10）：以前没有 fallback 时一律重试到上限（11 次请求、约 2.5 分钟）；应对按系列不再重试的模型
                        // （`stops_on_repeated_overload`）在第 3 次过载后报 `Repeated 529 Overloaded errors`。
                        Phase::Head
                            if !self.route.options.sandbox
                                && stops_on_repeated_overload(&self.selection.model) =>
                        {
                            return Err(ModelError::Overloaded {
                                message: REPEATED_OVERLOAD.to_owned(),
                            });
                        }
                        Phase::Head => {}
                        // 流内第 3 次过载、没有 fallback：走 G（代替非流式重发），不看模型系列。
                        Phase::Stream => return self.resend().ok_or_else(failed),
                    }
                }
                match phase {
                    Phase::Head => self.backoff(verdict),
                    Phase::Stream => self.backoff(verdict).or_else(|| self.resend()),
                }
            }
        };
        delay.ok_or_else(failed)
    }

    /// 退避等待（认 Retry-After，规则见 `RetryPolicy::delay`）；次数用尽时为 None。
    fn backoff(&self, verdict: &Verdict) -> Option<Duration> {
        let retry = &self.route.options.retry;
        if self.attempt > retry.max_retries {
            return None;
        }
        Some(retry.delay(self.attempt, verdict.retry_after, jitter()))
    }

    /// G：一次流式重发代替非流式重发，不等待、不受次数上限限制；用过之后为 None（provider-errors.md §3.2）。
    pub(super) fn resend(&mut self) -> Option<Duration> {
        (!std::mem::replace(&mut self.resent, true)).then_some(Duration::ZERO)
    }
}
