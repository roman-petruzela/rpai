//! DuckDuckGo HTML search.

use reqwest::{
    header::{ACCEPT, ACCEPT_LANGUAGE, USER_AGENT},
    Url,
};
use scraper::{ElementRef, Html, Selector};
use serde::Serialize;
use std::{fmt, time::Duration};

const SEARCH_URL: &str = "https://html.duckduckgo.com/html/";
const BROWSER_AGENT: &str =
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36";
const SEARCH_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_RESULTS: usize = 5;
const MAX_SNIPPET_CHARS: usize = 400;

#[derive(Clone, Debug, Serialize)]
pub struct SearchResult {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

#[derive(Debug)]
pub enum SearchError {
    Request(String),
    NoResults,
}

impl fmt::Display for SearchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Request(error) => write!(f, "search request failed: {error}"),
            Self::NoResults => f.write_str("search returned no parsable results"),
        }
    }
}

pub async fn search(
    client: &reqwest::Client,
    query: &str,
) -> Result<Vec<SearchResult>, SearchError> {
    let html = client
        .post(SEARCH_URL)
        .timeout(SEARCH_TIMEOUT)
        .header(USER_AGENT, BROWSER_AGENT)
        .header(ACCEPT, "text/html,application/xhtml+xml")
        .header(ACCEPT_LANGUAGE, "cs-CZ,cs;q=0.9,en;q=0.8")
        .form(&[("q", query), ("kl", "cz-cs")])
        .send()
        .await
        .and_then(|response| response.error_for_status())
        .map_err(|error| SearchError::Request(error.to_string()))?
        .text()
        .await
        .map_err(|error| SearchError::Request(error.to_string()))?;

    let results = parse_results(&html);
    if results.is_empty() {
        return Err(SearchError::NoResults);
    }
    Ok(results)
}

fn visible_text(element: ElementRef<'_>) -> String {
    element
        .text()
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ")
}

/// DuckDuckGo wraps result links in a redirect (`//duckduckgo.com/l/?uddg=`).
/// Returns the real target so citations point at the actual source.
fn resolve_link(href: &str) -> Option<String> {
    let absolute = if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    };
    let url = Url::parse(&absolute).ok()?;
    let target = if url.path().starts_with("/l/") {
        let uddg = url.query_pairs().find(|(key, _)| key == "uddg")?.1;
        Url::parse(&uddg).ok()?
    } else {
        url
    };
    matches!(target.scheme(), "http" | "https").then(|| target.to_string())
}

fn parse_results(html: &str) -> Vec<SearchResult> {
    let document = Html::parse_document(html);
    let (Ok(result_sel), Ok(title_sel), Ok(snippet_sel)) = (
        Selector::parse(".result"),
        Selector::parse(".result__a"),
        Selector::parse(".result__snippet"),
    ) else {
        return Vec::new();
    };

    document
        .select(&result_sel)
        .filter(|result| !result.value().classes().any(|c| c == "result--ad"))
        .filter_map(|result| {
            let title_element = result.select(&title_sel).next()?;
            let title = visible_text(title_element);
            let url = resolve_link(title_element.value().attr("href")?)?;
            let snippet = result
                .select(&snippet_sel)
                .next()
                .map(visible_text)
                .unwrap_or_default();
            (!title.is_empty()).then(|| SearchResult {
                title,
                url,
                snippet: crate::text::truncate_chars(&snippet, MAX_SNIPPET_CHARS),
            })
        })
        .take(MAX_RESULTS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_redirect_links() {
        assert_eq!(
            resolve_link("//duckduckgo.com/l/?uddg=https%3A%2F%2Fwww.rust-lang.org%2Fcs%2F&rut=x"),
            Some("https://www.rust-lang.org/cs/".to_string())
        );
        assert_eq!(resolve_link("javascript:alert(1)"), None);
    }

    #[test]
    fn parses_result_markup() {
        let html = r#"
            <div class="result result--ad"><a class="result__a" href="https://ads.example/">Ad</a></div>
            <div class="result">
              <a class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fexample.com%2F">Example <b>title</b></a>
              <a class="result__snippet">Some   snippet</a>
            </div>"#;
        let results = parse_results(html);
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title, "Example title");
        assert_eq!(results[0].url, "https://example.com/");
        assert_eq!(results[0].snippet, "Some snippet");
    }
}
