use rust_cli_kernel_api::incognito::IncognitoProfile;

use super::*;
use crate::dream_golden::{strings, text_golden};

fn rows() -> Vec<DreamSource> {
    text_golden()["sessionRows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| DreamSource {
            id: SessionId::new(row["id"].as_str().unwrap()),
            task_type: row["taskType"].as_str().map(str::to_owned),
            workspace_id: row["workspaceID"].as_str().map(str::to_owned),
            directory: row["directory"].as_str().unwrap().to_owned(),
            incognito: None,
        })
        .collect()
}

#[test]
fn every_filter_keeps_what_nodes_filter_keeps() {
    let rows = rows();
    for case in text_golden()["sessionFilters"].as_array().unwrap() {
        let kept = select_dream_sessions(
            &SessionId::new("cur"),
            case["workspacePath"].as_str().unwrap(),
            case["workspaceIdentity"].as_str(),
            &rows,
        );
        let kept: Vec<String> = kept.iter().map(|id| id.as_str().to_owned()).collect();
        assert_eq!(kept, strings(&case["kept"]), "{}", case["name"]);
    }
}

fn source(id: &str, incognito: Option<IncognitoProfile>) -> DreamSource {
    DreamSource {
        id: SessionId::new(id),
        task_type: Some("interactive".to_owned()),
        workspace_id: None,
        directory: "/w".to_owned(),
        incognito,
    }
}

#[test]
fn an_incognito_session_without_memory_never_feeds_a_dream() {
    // Node `incognitoExcludes(profile, "memory")`: excluded unless the profile keeps memory.
    let keeps = IncognitoProfile {
        memory: true,
        ..IncognitoProfile::LOCKDOWN
    };
    let rows = vec![
        source("plain", None),
        source("locked", Some(IncognitoProfile::LOCKDOWN)),
        source("keeps", Some(keeps)),
    ];
    let kept = select_dream_sessions(&SessionId::new("cur"), "/w", None, &rows);
    let kept: Vec<&str> = kept.iter().map(SessionId::as_str).collect();
    assert_eq!(kept, ["plain", "keeps"]);
}

#[test]
fn the_current_session_is_never_a_source() {
    let rows = vec![source("cur", None), source("other", None)];
    let kept = select_dream_sessions(&SessionId::new("cur"), "/w", None, &rows);
    assert_eq!(kept, [SessionId::new("other")]);
}
