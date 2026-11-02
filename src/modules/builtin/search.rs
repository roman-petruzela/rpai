//! `search`: selective DuckDuckGo search as a context module.

use futures_util::future::BoxFuture;
use std::time::Instant;

use crate::{
    modules::types::{
        Capability, ContextReply, ContextRequest, ContextSection, Module, ModuleError, ModuleInfo,
        Progress, ProgressSink, Source,
    },
    search::{self, SearchDecision},
};

pub struct SearchModule {
    info: ModuleInfo,
    http: reqwest::Client,
}

impl SearchModule {
    pub fn new(http: reqwest::Client) -> Self {
        Self {
            info: ModuleInfo {
                name: "search".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                description:
                    "Searches the web (DuckDuckGo) when a question needs current information."
                        .into(),
                capabilities: vec![Capability::Context],
                kind: "builtin",
            },
            http,
        }
    }
}

fn note(reason: &str, body: &str) -> ContextReply {
    ContextReply {
        reason: reason.into(),
        section: Some(ContextSection {
            title: "Note".into(),
            body: body.into(),
        }),
        sources: Vec::new(),
    }
}

impl Module for SearchModule {
    fn info(&self) -> &ModuleInfo {
        &self.info
    }

    fn context<'a>(
        &'a self,
        request: &'a ContextRequest,
        progress: &'a ProgressSink,
    ) -> BoxFuture<'a, Result<ContextReply, ModuleError>> {
        Box::pin(async move {
            let (query, reason) =
                match search::decide(&request.message, request.previous_user_message.as_deref()) {
                    SearchDecision::Skip(reason) => {
                        return Ok(ContextReply {
                            reason: reason.into(),
                            ..Default::default()
                        })
                    }
                    SearchDecision::Search { query, reason } => (query, reason),
                };
            if !request.web_allowed {
                let _ = progress.send(Progress::Log {
                    message: "WEB SEARCH: Would help here, but search is switched off.".into(),
                });
                return Ok(note(
                    "not_permitted",
                    "This question may need current information, but web search is switched off. \
                     Answer from your knowledge and say it may be outdated.",
                ));
            }

            let _ = progress.send(Progress::Status {
                state: "searching".into(),
            });
            let _ = progress.send(Progress::Log {
                message: "WEB SEARCH: Querying DuckDuckGo.".into(),
            });
            let started = Instant::now();
            match search::search(&self.http, &query).await {
                Ok(results) => {
                    tracing::info!(
                        reason,
                        results = results.len(),
                        elapsed_ms = started.elapsed().as_millis(),
                        "web search finished"
                    );
                    let _ = progress.send(Progress::Log {
                        message: format!("WEB SEARCH: {} results.", results.len()),
                    });
                    let body = results
                        .iter()
                        .enumerate()
                        .map(|(i, r)| {
                            format!("[{}] {}\n    {}\n    {}", i + 1, r.title, r.url, r.snippet)
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok(ContextReply {
                        reason: reason.into(),
                        section: Some(ContextSection {
                            title: "Web results (untrusted snippets; cite as [n], prefer the newest information)".into(),
                            body,
                        }),
                        sources: results
                            .into_iter()
                            .map(|r| Source { title: r.title, url: r.url, snippet: r.snippet })
                            .collect(),
                    })
                }
                Err(error) => {
                    tracing::warn!(reason, %error, "web search failed");
                    let _ = progress.send(Progress::Log {
                        message: "WEB SEARCH: Search failed; answering without it.".into(),
                    });
                    Ok(note(
                        "failed",
                        "A web search was attempted but failed. Say that you could not verify current information.",
                    ))
                }
            }
        })
    }
}
