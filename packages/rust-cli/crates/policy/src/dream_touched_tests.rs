use serde_json::Value;

use super::*;

/// Node's `collectDreamTouchedPaths` over the call scripts of the goldens: each case is a run of calls, and the touched set keeps
/// the first-seen order.
#[cfg(unix)]
#[test]
fn every_script_touches_what_node_touches() {
    let golden: Value =
        serde_json::from_str(include_str!("../tests/golden/dream-touched-paths.json"))
            .expect("the touched paths golden parses");
    let root = golden["root"].as_str().unwrap();
    for case in golden["cases"].as_array().unwrap() {
        let working_directory = case["workingDirectory"].as_str().unwrap();
        let scope = AgentScope {
            root,
            working_directory,
        };
        let mut touched: Vec<String> = Vec::new();
        for call in case["calls"].as_array().unwrap() {
            for path in dream_touched_paths(call["name"].as_str().unwrap(), &call["input"], &scope)
            {
                if !touched.contains(&path) {
                    touched.push(path);
                }
            }
        }
        let expected: Vec<String> = case["touched"]
            .as_array()
            .unwrap()
            .iter()
            .map(|path| path.as_str().unwrap().to_owned())
            .collect();
        assert_eq!(touched, expected, "{}", case["name"]);
    }
}
