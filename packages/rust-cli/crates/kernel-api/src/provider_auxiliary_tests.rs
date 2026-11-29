//! Node `auxiliaryModelOptions`: the first reasoning level of the card and `min(5000, the card's output limit)`.

use super::*;

struct Directory(ModelCatalog);

#[async_trait]
impl ModelDirectory for Directory {
    async fn catalog(&self) -> ModelCatalog {
        self.0.clone()
    }
}

fn card(levels: &[&str], max: u64) -> CatalogModel {
    CatalogModel {
        provider: "p".to_owned(),
        provider_name: "P".to_owned(),
        model: "m".to_owned(),
        protocol: WireProtocol::AnthropicMessages,
        reasoning_levels: levels.iter().map(|level| (*level).to_owned()).collect(),
        default_reasoning_level: None,
        context_window: 200_000,
        max_output_tokens: max,
        capabilities: ModelCapabilities::default(),
        connection: None,
        host: None,
    }
}

async fn ask(models: Vec<CatalogModel>) -> (ModelSelection, u32) {
    let directory = Directory(ModelCatalog {
        revision: 1,
        models,
        default: None,
    });
    let mut selection = ModelSelection::new("p", "m");
    selection.reasoning = Some("high".to_owned());
    auxiliary_selection(Some(&directory), selection).await
}

#[tokio::test]
async fn the_first_level_and_the_smaller_limit_win() {
    let (selection, max) = ask(vec![card(&["low", "high"], 32_000)]).await;
    assert_eq!((selection.reasoning.as_deref(), max), (Some("low"), 5_000));
    let (selection, max) = ask(vec![card(&["minimal", "low"], 4_000)]).await;
    assert_eq!(
        (selection.reasoning.as_deref(), max),
        (Some("minimal"), 4_000)
    );
}

#[tokio::test]
async fn a_card_without_levels_or_limit_keeps_the_selection_and_5000() {
    let (selection, max) = ask(vec![card(&[], 0)]).await;
    assert_eq!((selection.reasoning.as_deref(), max), (Some("high"), 5_000));
}

#[tokio::test]
async fn an_unlisted_model_and_no_directory_keep_the_selection_and_5000() {
    let (selection, max) = ask(Vec::new()).await;
    assert_eq!((selection.reasoning.as_deref(), max), (Some("high"), 5_000));
    let mut chosen = ModelSelection::new("p", "m");
    chosen.reasoning = Some("high".to_owned());
    let (selection, max) = auxiliary_selection(None, chosen).await;
    assert_eq!((selection.reasoning.as_deref(), max), (Some("high"), 5_000));
}
