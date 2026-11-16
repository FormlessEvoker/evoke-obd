use evoke_obd::adapter::{CommandError, Elm};
use evoke_obd::transcript;
use evoke_obd::transport::ReplayTransport;

fn replay(name: &str) -> Elm<ReplayTransport> {
    let path = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    let exchanges = transcript::load(path.as_ref()).expect("load fixture");
    Elm::new(ReplayTransport::new(exchanges))
}

#[test]
fn info_sequence_against_plain_elm327() {
    let mut elm = replay("synthetic_elm327_info.txt");
    elm.init().unwrap();
    let id = elm.identify().unwrap();
    assert_eq!(id.elm_id, "ELM327 v1.4b");
    assert!(!id.is_stn());
    assert_eq!(elm.voltage().unwrap(), 12.6);
    assert_eq!(elm.protocol().unwrap(), "AUTO");
    assert_eq!(elm.into_transport().remaining(), 0);
}

#[test]
fn detects_stn_adapter() {
    // SYNTHETIC: STI string shape is illustrative, not captured from an OBDLink EX.
    let t = "> ATI\n< ELM327 v1.4b\\r\\r\n> STI\n< STN2100 v5.0.0\\r\\r\n";
    let mut elm = Elm::new(ReplayTransport::new(transcript::parse(t).unwrap()));
    let id = elm.identify().unwrap();
    assert_eq!(id.stn_id.as_deref(), Some("STN2100 v5.0.0"));
}

#[test]
fn replay_rejects_unexpected_command() {
    let mut elm = replay("synthetic_elm327_info.txt");
    let err = elm.send_raw("ATI").unwrap_err();
    assert!(matches!(err, CommandError::Io(_)), "{err}");
}
