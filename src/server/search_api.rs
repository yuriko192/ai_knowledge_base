use std::collections::HashMap;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    engine::{GrepRequest, SearchMode, SearchRequest},
    error::{EngineError, Result},
    server::{
        api::{is_htmx, parse_payload},
        server::AppState,
        views::search::{Hit, render_matches, render_results, render_status},
    },
};

const MAX_QUERY_CHARS: usize = 500;

#[derive(Default)]
struct Filters {
    tags: Vec<String>,
    path_prefix: Option<String>,
    synced: Option<bool>,
}

/// Takes `tag:`, `path:` and `synced:` out of the words of a query. Quoted text stays as it is.
fn split_filters(query: &str) -> (String, Filters) {
    let mut filters = Filters::default();
    let mut found = false;
    let parts: Vec<String> = query
        .split('"')
        .enumerate()
        .map(|(index, part)| {
            if index % 2 == 1 {
                return part.to_string();
            }
            part.split_inclusive(char::is_whitespace)
                .filter(|piece| {
                    let word = piece.trim_end();
                    if let Some(tag) = word.strip_prefix("tag:").filter(|t| !t.is_empty()) {
                        filters.tags.push(tag.to_string());
                    } else if let Some(path) = word.strip_prefix("path:").filter(|p| !p.is_empty())
                    {
                        filters.path_prefix = Some(path.to_string());
                    } else if let Some(synced) = word.strip_prefix("synced:").and_then(yes_or_no) {
                        filters.synced = Some(synced);
                    } else {
                        return true;
                    }
                    found = true;
                    false
                })
                .collect()
        })
        .collect();
    let text = parts.join("\"");
    let text = if found { text.trim().to_string() } else { text };
    (text, filters)
}

fn yes_or_no(value: &str) -> Option<bool> {
    match value {
        "yes" | "true" => Some(true),
        "no" | "false" => Some(false),
        _ => None,
    }
}

pub async fn search(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Result<Response> {
    let param = |name: &str| {
        params
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    };
    let raw = params.get("query").map_or("", String::as_str);
    if raw.chars().count() > MAX_QUERY_CHARS {
        return Err(EngineError::InvalidSearch(format!(
            "the query is longer than {MAX_QUERY_CHARS} characters"
        )));
    }
    let (query, filters) = split_filters(raw);
    let Filters {
        mut tags,
        mut path_prefix,
        mut synced,
    } = filters;
    if let Some(value) = param("confluence_synced") {
        synced = Some(yes_or_no(value).ok_or_else(|| {
            EngineError::InvalidSearch(format!("invalid confluence_synced '{value}'"))
        })?);
    }
    if let Some(list) = param("tags") {
        tags.extend(list.split(',').map(str::trim).map(str::to_string));
        tags.retain(|tag| !tag.is_empty());
    }
    if let Some(path) = param("path_prefix") {
        path_prefix = Some(path.to_string());
    }
    let limit = match param("limit") {
        Some(limit) => Some(
            limit
                .parse()
                .map_err(|_| EngineError::InvalidSearch(format!("invalid limit '{limit}'")))?,
        ),
        None => None,
    };
    // The dialog keeps the page's project and subproject, and `scope` says which of them count.
    let scope = param("scope");
    let project_id = param("project").filter(|_| scope != Some("all"));
    let subproject = param("subproject")
        .filter(|_| scope.is_none_or(|s| s == "subproject"))
        .map(str::to_string);
    let project = match project_id {
        Some(id) => Some(state.engine.resolve_project_slug(id).await?),
        None => None,
    };
    let mode = match param("mode").unwrap_or("hybrid") {
        "hybrid" => Some(SearchMode::Hybrid),
        "keyword" => Some(SearchMode::Keyword),
        "semantic" => Some(SearchMode::Semantic),
        "exact" => None,
        other => {
            return Err(EngineError::InvalidSearch(format!(
                "unknown mode '{other}'"
            )));
        }
    };
    let html = is_htmx(&headers);
    let names: HashMap<String, String> = if html && project.is_none() {
        state
            .engine
            .list_project_summaries()
            .await
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect()
    } else {
        HashMap::new()
    };

    let Some(mode) = mode else {
        let response = state
            .engine
            .grep_documents(GrepRequest {
                pattern: if query.trim().is_empty() {
                    String::new()
                } else {
                    regex::escape(&query)
                },
                project,
                subproject,
                tags,
                path_prefix,
                confluence_synced: synced,
                ignore_case: true,
                limit,
            })
            .await?;
        if !html {
            return Ok(Json(response).into_response());
        }
        let hits: Vec<Hit> = response
            .matches
            .iter()
            .map(|m| Hit {
                project_id: &m.project_id,
                document_id: &m.document_id,
                project_name: names.get(&m.project_id).map(String::as_str),
            })
            .collect();
        return Ok(render_matches(&response, &hits, &query).into_response());
    };

    let response = state
        .engine
        .search(SearchRequest {
            query: query.clone(),
            mode,
            project,
            subproject,
            tags,
            path_prefix,
            confluence_synced: synced,
            limit,
        })
        .await?;
    if !html {
        return Ok(Json(response).into_response());
    }
    Ok(render_results(&response, &names, !query.trim().is_empty()).into_response())
}

pub async fn status(State(state): State<AppState>, headers: HeaderMap) -> Result<Response> {
    let projects = state.engine.search_status().await;
    if is_htmx(&headers) {
        return Ok(render_status(&projects).into_response());
    }
    Ok(Json(json!({ "projects": projects })).into_response())
}

#[derive(Deserialize)]
struct ReindexRequest {
    project: String,
}

pub async fn reindex(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response> {
    let request: ReindexRequest = parse_payload(&headers, &body)?;
    let slug = state.engine.resolve_project_slug(&request.project).await?;
    state.engine.reindex_search(&slug).await?;
    Ok(Json(json!({})).into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_are_taken_out_of_the_query() {
        let split = |query: &str| {
            let (text, filters) = split_filters(query);
            let path = filters.path_prefix.unwrap_or_default();
            (text, filters.tags.join(","), path)
        };
        for (query, text, tags, path) in [
            ("foo bar ", "foo bar ", "", ""),
            ("foo tag:api bar", "foo bar", "api", ""),
            ("tag:a tag:b path:x/ foo", "foo", "a,b", "x/"),
            ("path:x/ path:y/", "", "", "y/"),
            ("foo \"tag:api path:x\"", "foo \"tag:api path:x\"", "", ""),
            ("tag: path: mytag:x", "tag: path: mytag:x", "", ""),
        ] {
            let expected = (text.to_string(), tags.to_string(), path.to_string());
            assert_eq!(split(query), expected, "{query}");
        }
    }

    #[test]
    fn synced_is_a_filter_only_with_a_known_value() {
        for (query, text, synced) in [
            ("synced:yes foo", "foo", Some(true)),
            ("foo synced:false", "foo", Some(false)),
            ("synced:maybe", "synced:maybe", None),
            ("\"synced:yes\"", "\"synced:yes\"", None),
        ] {
            let (rest, filters) = split_filters(query);
            assert_eq!((rest.as_str(), filters.synced), (text, synced));
        }
    }
}
