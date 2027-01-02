// Copyright (C) 2026 PDG Global Limited
// SPDX-License-Identifier: AGPL-3.0-or-later

pub mod anthropic;
pub mod fallback;
pub mod openai;
pub mod types;

use async_trait::async_trait;
use futures::Stream;
use rusty_core::{ModelEntry, ProviderType, Message, RustyError, ToolDefinition, UsageInfo};
use std::pin::Pin;
use std::sync::Arc;

/// Turn a failed request into an error that says what went wrong in plain
/// words. reqwest's own text ("error sending request for url (...)") hides
/// the cause, such as a refused connection or an unknown host, in its
/// source chain.
pub(crate) fn request_error(e: reqwest::Error) -> RustyError {
    RustyError::Http(describe_request_error(e))
}

/// How a failed name lookup reads in the cause, across platforms.
const DNS_FAILURES: [&str; 4] = [
    "dns error",
    "failed to lookup address",
    "nodename nor servname",
    "name or service not known",
];

fn describe_request_error(e: reqwest::Error) -> String {
    // scheme://host, with the port only when it isn't the default.
    let host = e
        .url()
        .and_then(|u| {
            let h = u.host_str()?;
            Some(match u.port() {
                Some(p) => format!("{}://{h}:{p}", u.scheme()),
                None => format!("{}://{h}", u.scheme()),
            })
        })
        .map(|h| rusty_core::escape::visible_text(&h))
        .unwrap_or_else(|| "the server".to_string());
    // The innermost cause, e.g. "Connection refused (os error 61)".
    let mut chain: Vec<String> = Vec::new();
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(&e);
    while let Some(s) = src {
        chain.push(s.to_string());
        src = s.source();
    }
    let all = chain.join(": ").to_ascii_lowercase();
    let (timeout, connect) = (e.is_timeout(), e.is_connect());
    let decode = e.is_decode() || e.is_body();
    // With no source, the error's own text, minus the URL (its path, query
    // or credentials must not reach the screen).
    let root = rusty_core::escape::visible_text(&match chain.last() {
        Some(last) => last.clone(),
        None => e.without_url().to_string(),
    });
    if timeout {
        format!("{host} didn't answer in time. Check that it's up, or try again.")
    } else if all.contains("connection refused") {
        format!(
            "Couldn't connect to {host}: nothing is listening there. \
             Is the server running, and is the address right?"
        )
    } else if DNS_FAILURES.iter().any(|p| all.contains(p)) {
        format!("Couldn't find {host}. Check the API address in /settings.")
    } else if all.contains("certificate") || all.contains("tls") || all.contains("ssl") {
        format!("Couldn't make a secure connection to {host}: {root}")
    } else if connect {
        format!("Couldn't connect to {host}: {root}")
    } else if decode {
        format!("{host} sent a reply Rusty couldn't read: {root}")
    } else {
        format!("The request to {host} failed: {root}")
    }
}

pub use anthropic::AnthropicProvider;
pub use fallback::FallbackProvider;
pub use openai::OpenAiProvider;
pub use types::*;

#[derive(Debug, Clone)]
pub struct ProviderConfig {
    pub api_key: String,
    pub api_base: String,
    pub model: String,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub thinking_budget: Option<u32>,
    /// Extra HTTP headers to send with every request to this provider.
    /// Used by providers like Kimi that require custom headers for routing.
    pub extra_headers: Option<std::collections::HashMap<String, String>>,
}

impl ProviderConfig {
    /// Build a `ProviderConfig` from a model registry entry and an API key.
    pub fn from_model_entry(entry: &ModelEntry, api_key: String) -> Self {
        Self {
            api_key,
            api_base: entry.api_base.clone(),
            model: entry.model.clone(),
            max_tokens: entry.max_tokens,
            temperature: entry.temperature,
            thinking_budget: entry.thinking_budget,
            extra_headers: entry.extra_headers.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct MessageRequest {
    pub model: String,
    pub system: Option<String>,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub thinking_budget: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct MessageResponse {
    pub content: Vec<rusty_core::ContentBlock>,
    pub usage: UsageInfo,
    pub stop_reason: Option<String>,
}

#[derive(Debug, Clone)]
pub enum StreamEvent {
    TextDelta(String),
    ThinkingDelta(String),
    ToolCallDelta {
        index: usize,
        id: Option<String>,
        name: Option<String>,
        arguments_delta: String,
    },
    Usage(UsageInfo),
    Done {
        stop_reason: Option<String>,
    },
    Error(String),
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &str;
    fn model(&self) -> &str;

    async fn create_message(&self, request: MessageRequest) -> Result<MessageResponse, RustyError>;

    async fn create_message_stream(
        &self,
        request: MessageRequest,
    ) -> Result<Pin<Box<dyn Stream<Item = Result<StreamEvent, RustyError>> + Send>>, RustyError>;
}

/// Create a provider instance for the given provider type and configuration.
///
/// This is the central factory that maps `ProviderType` → concrete `LlmProvider`
/// implementation.
pub fn create_provider(
    provider_type: ProviderType,
    config: ProviderConfig,
) -> Result<Arc<dyn LlmProvider>, RustyError> {
    match provider_type {
        ProviderType::OpenAI => {
            let provider = OpenAiProvider::new(config)?;
            Ok(Arc::new(provider))
        }
        ProviderType::Anthropic => {
            let provider = AnthropicProvider::new(config)?;
            Ok(Arc::new(provider))
        }
    }
}

/// Convenience: build a provider directly from a model registry entry.
pub fn create_provider_from_entry(
    entry: &ModelEntry,
    api_key: String,
) -> Result<Arc<dyn LlmProvider>, RustyError> {
    let config = ProviderConfig::from_model_entry(entry, api_key);
    create_provider(entry.provider, config)
}

#[cfg(test)]
mod request_error_tests {
    use super::*;

    #[tokio::test]
    async fn refused_connection_says_nothing_is_listening() {
        // Bind then drop, so the port is free and connecting is refused.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let e = reqwest::Client::new()
            .get(format!("http://127.0.0.1:{port}/v1/chat/completions"))
            .send()
            .await
            .unwrap_err();
        let msg = request_error(e).to_string();
        assert!(msg.starts_with(&format!("Couldn't connect to http://127.0.0.1:{port}")), "{msg}");
        assert!(msg.contains("nothing is listening"), "{msg}");
        assert!(!msg.contains("error sending request"), "{msg}");
    }

    #[tokio::test]
    async fn an_error_without_a_cause_never_shows_the_full_url() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = sock.read(&mut buf);
            let _ = sock.write_all(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n");
        });
        let e = reqwest::Client::new()
            .get(format!("http://user:pass@127.0.0.1:{port}/v1/secret-path?key=abc"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap_err();
        let msg = request_error(e).to_string();
        assert!(msg.contains(&format!("http://127.0.0.1:{port}")), "{msg}");
        for leak in ["secret-path", "key=abc", "user", "pass"] {
            assert!(!msg.contains(leak), "{msg}");
        }
    }

    #[tokio::test]
    async fn unknown_host_says_check_the_address() {
        let e = reqwest::Client::new()
            .get("http://no-such-host.invalid/v1")
            .send()
            .await
            .unwrap_err();
        let msg = request_error(e).to_string();
        assert!(
            msg.starts_with("Couldn't find http://no-such-host.invalid.")
                || msg.starts_with("Couldn't connect to http://no-such-host.invalid:"),
            "{msg}"
        );
    }
}
