use super::setup::parse_models;

#[test]
fn model_list_parses_sorts_and_dedups() {
    let models =
        parse_models(r#"{"data":[{"id":"beta"},{"id":"alpha"},{"id":"alpha"},"gamma"]}"#).unwrap();
    assert_eq!(models, ["alpha", "beta", "gamma"]);
    assert!(parse_models(r#"{"data":[]}"#).is_err());
}
