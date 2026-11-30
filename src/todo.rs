//! What Linear says is **yours and not begun** (#264).
//!
//! The board is the place for work in flight (#241). A ticket nobody has
//! started is not that, and it is not an inbox row either: an inbox is
//! skimmed, a queue is **chosen from**, which is what tiles are for. So it
//! gets the second page of the start screen rather than the board or a
//! panel.
//!
//! **Linear decides what counts as not begun** (#155), and the table is the
//! one the board already keeps: `ticket::Status::from_type`. Not begun is
//! `triage`/`backlog`/`unstarted`, which is [`Status::Backlog`] and
//! [`Status::Todo`] — and `duplicate`, which Linear reports as a state type
//! of its own, is [`Status::Cancelled`] there, so it falls out without a
//! rule of its own.
//!
//! The key, the keychain and `curl` are the inbox's (#241); only the query
//! is this module's own.

use std::time::Duration;

use serde::Deserialize;

use crate::inbox::{Error, ask};
use crate::ticket::{Status, Ticket};

/// How often the queue is asked. A backlog does not move minute to minute,
/// but the inbox's own rhythm is a minute and two queries an hour apart
/// would only be two things to think about.
pub const POLL: Duration = Duration::from_secs(60);

/// How many the query asks for. A queue longer than this is not one anybody
/// reads to the end; this is the ceiling, not the expectation.
const LIMIT: usize = 100;

/// The one request. `$N` is the only thing substituted into it.
///
/// `orderBy: updatedAt` is Linear's own, newest first: a ticket somebody
/// touched this week is a likelier next thing than one that has sat since
/// August. The states are asked for by **type**, not by name — the teams
/// here call the same type `Backlog`, `📂 할 일` and `Todo`.
const QUERY: &str = r#"query { issues(first: $N, orderBy: updatedAt, filter: { assignee: { isMe: { eq: true } }, state: { type: { in: ["triage","backlog","unstarted"] } } }) { nodes { identifier title url state { name type } } } }"#;

#[derive(Deserialize)]
struct Resp {
    data: Option<Data>,
    #[serde(default)]
    errors: Vec<GqlError>,
}

#[derive(Deserialize)]
struct GqlError {
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct Data {
    issues: Nodes,
}

#[derive(Deserialize)]
struct Nodes {
    nodes: Vec<Raw>,
}

#[derive(Deserialize)]
struct Raw {
    #[serde(default)]
    identifier: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    state: Option<StateRaw>,
}

#[derive(Deserialize)]
struct StateRaw {
    #[serde(default)]
    name: String,
    #[serde(rename = "type", default)]
    kind: String,
}

/// The body of the one request, as JSON.
fn request_body() -> String {
    let query = QUERY.replace("$N", &LIMIT.to_string());
    serde_json::json!({ "query": query }).to_string()
}

/// The queue in an API answer, in the order it gave them.
///
/// The filter is in the query, and it is **also** here: the gate that says
/// what has not begun belongs with the word for it, not with the wire
/// format, and an answer that arrives with something started in it is not
/// one this page may draw. A GraphQL error comes back with HTTP 200, so the
/// body is the only thing that says whether the answer is any good.
pub fn parse(body: &str) -> Result<Vec<Ticket>, Error> {
    let resp: Resp = serde_json::from_str(body).map_err(|e| Error::Response(e.to_string()))?;
    if !resp.errors.is_empty() {
        let first = resp.errors.into_iter().map(|e| e.message).find(|m| !m.is_empty());
        return Err(Error::Response(first.unwrap_or_else(|| "GraphQL error".into())));
    }
    let Some(data) = resp.data else {
        return Err(Error::Response("no data".into()));
    };
    Ok(data
        .issues
        .nodes
        .into_iter()
        .filter(|r| !r.identifier.is_empty())
        .filter_map(|r| {
            let state = r.state.unwrap_or(StateRaw { name: String::new(), kind: String::new() });
            let status = Status::from_type(&state.kind);
            status.filter(|s| s.not_started()).map(|status| Ticket {
                key: r.identifier,
                workspace: None,
                status: Some(status),
                state_name: state.name,
                title: r.title,
                canonical_url: r.url,
            })
        })
        .collect())
}

/// One look at the queue. Blocks; call it off the engine thread.
pub fn fetch() -> Result<Vec<Ticket>, Error> {
    ask(&request_body()).and_then(|body| parse(&body))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn body(nodes: &str) -> String {
        format!("{{\"data\":{{\"issues\":{{\"nodes\":[{nodes}]}}}}}}")
    }

    fn row(key: &str, state: &str, kind: &str) -> String {
        format!(
            "{{\"identifier\":\"{key}\",\"title\":\"t\",\
\"url\":\"https://linear.app/cookieplace/issue/{key}/t\",\
\"state\":{{\"name\":\"{state}\",\"type\":\"{kind}\"}}}}"
        )
    }

    /// The query asks Linear for the viewer's own, by state **type**: the
    /// teams here call one type `Backlog`, `📂 할 일` and `Todo`, so a query
    /// written against names would miss two of the three (#264).
    #[test]
    fn the_query_asks_for_what_is_mine_and_has_not_begun() {
        let body = request_body();
        for wanted in ["isMe", "triage", "backlog", "unstarted", "first: 100", "orderBy: updatedAt", "identifier"] {
            assert!(body.contains(wanted), "{wanted} missing from {body}");
        }
        assert!(!body.contains("$N"), "limit not substituted: {body}");
    }

    /// Anything the service calls begun, finished or filed away is not this
    /// page's, however it arrives — the gate is the word, not the query.
    /// `duplicate` is a state type of Linear's own and the board already
    /// reads it as cancelled (`Status::from_type`).
    #[test]
    fn only_what_has_not_begun_survives_the_answer() {
        let rows = [
            row("DEV-1", "Todo", "unstarted"),
            row("DEV-2", "Backlog", "backlog"),
            row("PJM-3", "\u{1f4c2} 할 일", "backlog"),
            row("DEV-4", "Triage", "triage"),
            row("DEV-5", "In Progress", "started"),
            row("DEV-6", "Done", "completed"),
            row("DEV-7", "Duplicate", "duplicate"),
            row("DEV-8", "Cancelled", "canceled"),
        ];
        let got = parse(&body(&rows.join(","))).expect("a good answer");
        let keys: Vec<&str> = got.iter().map(|t| t.key.as_str()).collect();
        assert_eq!(keys, ["DEV-1", "DEV-2", "PJM-3", "DEV-4"], "only the four that have not begun");
        assert_eq!(got[0].status, Some(Status::Todo));
        assert_eq!(got[1].status, Some(Status::Backlog));
        assert_eq!(got[2].state_name, "\u{1f4c2} 할 일", "the team's own name for it is kept");
    }

    /// The order the answer came in is the order the page shows: Linear was
    /// asked for newest first, and re-sorting here would throw that away.
    #[test]
    fn the_order_the_service_gave_is_kept() {
        let rows = [row("DEV-9", "Backlog", "backlog"), row("DEV-1", "Todo", "unstarted"), row("DEV-5", "Backlog", "backlog")];
        let got = parse(&body(&rows.join(","))).expect("a good answer");
        assert_eq!(got.iter().map(|t| t.key.as_str()).collect::<Vec<_>>(), ["DEV-9", "DEV-1", "DEV-5"]);
    }

    /// A ticket here opens where the board's does: the app first, the web
    /// after (#60). Both come out of Linear's own URL.
    #[test]
    fn a_ticket_here_opens_the_way_the_board_s_does() {
        let got = parse(&body(&row("DEV-6603", "Backlog", "backlog"))).expect("a good answer");
        let t = got.first().expect("one ticket");
        assert_eq!(t.app_url().as_deref(), Some("linear://cookieplace/issue/DEV-6603"));
        assert_eq!(t.url().as_deref(), Some("https://linear.app/cookieplace/issue/DEV-6603/t"));
    }

    /// A GraphQL error arrives with HTTP 200, so an empty queue and a
    /// broken one have to be told apart by the body (#241).
    #[test]
    fn a_graphql_error_is_not_an_empty_queue() {
        assert_eq!(parse("{\"data\":null,\"errors\":[{\"message\":\"nope\"}]}"), Err(Error::Response("nope".into())));
        assert_eq!(parse(&body("")), Ok(Vec::new()));
    }
}
