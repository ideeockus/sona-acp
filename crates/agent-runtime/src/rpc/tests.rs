use super::*;

fn parse(line: &str) -> Event {
    serde_json::from_str(line).unwrap()
}

#[test]
fn commands_match_pi_format() {
    let prompt = Command::Prompt {
        message: "hi".to_owned(),
    };
    assert_eq!(
        serde_json::to_string(&prompt).unwrap(),
        r#"{"type":"prompt","message":"hi"}"#
    );
    assert_eq!(
        serde_json::to_string(&Command::Abort).unwrap(),
        r#"{"type":"abort"}"#
    );
    assert_eq!(
        serde_json::to_string(&Command::GetAvailableModels).unwrap(),
        r#"{"type":"get_available_models"}"#
    );
}

#[test]
fn parses_the_events_runtime_uses() {
    // Samples from Pi's JSON event stream docs, including fields we ignore.
    assert_eq!(
        parse(
            r#"{"type":"tool_execution_start","toolCallId":"c1","toolName":"bash","args":{"command":"ls"}}"#
        ),
        Event::ToolExecutionStart {
            tool_call_id: "c1".to_owned(),
            tool_name: "bash".to_owned()
        }
    );
    assert_eq!(
        parse(
            r#"{"type":"tool_execution_end","toolCallId":"c1","toolName":"bash","result":{"content":[]},"isError":true}"#
        ),
        Event::ToolExecutionEnd {
            tool_call_id: "c1".to_owned(),
            tool_name: "bash".to_owned(),
            is_error: true
        }
    );
    assert_eq!(parse(r#"{"type":"agent_settled"}"#), Event::AgentSettled);
    assert_eq!(
        parse(r#"{"id":"p1","type":"response","command":"prompt","success":false,"error":"busy"}"#),
        Event::Response {
            command: "prompt".to_owned(),
            success: false,
            error: Some("busy".to_owned()),
            data: None,
        }
    );
}

#[test]
fn unknown_events_do_not_break_parsing() {
    assert_eq!(
        parse(r#"{"type":"message_update","assistantMessageEvent":{"type":"text_delta"}}"#),
        Event::Other
    );
}

#[tokio::test]
async fn reader_splits_on_line_feeds_only() {
    // A U+2028 inside a string, a CRLF line end and an empty line.
    let stream = "{\"type\":\"response\",\"command\":\"a\u{2028}b\",\"success\":true}\r\n\n{\"type\":\"agent_settled\"}\n";
    let mut reader = EventReader::new(stream.as_bytes());
    assert_eq!(
        reader.next().await.unwrap(),
        Some(Event::Response {
            command: "a\u{2028}b".to_owned(),
            success: true,
            error: None,
            data: None,
        })
    );
    assert_eq!(reader.next().await.unwrap(), Some(Event::AgentSettled));
    assert_eq!(reader.next().await.unwrap(), None);
}

#[tokio::test]
async fn garbage_on_stdout_is_an_error() {
    let mut reader = EventReader::new("Debugger attached.\n".as_bytes());
    assert!(reader.next().await.is_err());
}

#[tokio::test]
async fn writer_sends_one_line_per_command() {
    let mut buffer = Vec::new();
    let mut writer = CommandWriter::new(&mut buffer);
    writer
        .send(&Command::Steer {
            message: "also".to_owned(),
        })
        .await
        .unwrap();
    writer.send(&Command::Abort).await.unwrap();
    assert_eq!(
        String::from_utf8(buffer).unwrap(),
        "{\"type\":\"steer\",\"message\":\"also\"}\n{\"type\":\"abort\"}\n"
    );
}

#[tokio::test]
async fn reader_survives_cancellation_mid_line() {
    use tokio::io::AsyncWriteExt;
    use tokio::time::{Duration, timeout};

    let (mut pi, stdout) = tokio::io::duplex(64);
    let mut reader = EventReader::new(stdout);

    pi.write_all(br#"{"type":"agent_"#).await.unwrap();
    // The read is cancelled while half a line is buffered.
    assert!(
        timeout(Duration::from_millis(20), reader.next())
            .await
            .is_err()
    );

    pi.write_all(b"settled\"}\n").await.unwrap();
    assert_eq!(reader.next().await.unwrap(), Some(Event::AgentSettled));
}

#[tokio::test]
async fn last_line_without_line_feed_is_read() {
    let mut reader = EventReader::new(r#"{"type":"agent_settled"}"#.as_bytes());
    assert_eq!(reader.next().await.unwrap(), Some(Event::AgentSettled));
    assert_eq!(reader.next().await.unwrap(), None);
}

#[test]
fn available_models_keep_what_the_picker_shows() {
    let reply = parse(
        r#"{"type":"response","command":"get_available_models","success":true,"data":{"models":[
            {"id":"glm-5.3","name":"GLM 5.3","provider":"opencode-go","contextWindow":1000000,
             "cost":{"input":0.6,"output":2.2,"cacheRead":0.1},"reasoning":true,
             "api":"openai-completions","baseUrl":"https://opencode.ai/zen/go/v1"},
            {"id":"fake-1","provider":"fake"}]}}"#,
    );
    let Event::Response {
        data: Some(data), ..
    } = reply
    else {
        panic!("{reply:?}");
    };
    let models = available_models(data).unwrap();
    let (models, upstreams): (Vec<_>, Vec<_>) = models.into_iter().unzip();
    assert_eq!(models[0].provider, "opencode-go");
    assert_eq!(models[0].name, "GLM 5.3");
    assert_eq!(models[0].context_window, 1_000_000);
    assert_eq!(models[0].price.output, 2.2);
    // Pi's own providers carry no name or price for a custom model.
    assert_eq!(models[1].name, "fake-1");
    assert_eq!(models[1].price.input, 0.0);
    // Where the key proxy sends the model's requests (D127).
    assert_eq!(
        upstreams[0],
        Upstream {
            api: "openai-completions".to_owned(),
            base_url: "https://opencode.ai/zen/go/v1".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_line_past_the_limit_is_skipped_not_kept() {
    let huge = format!(
        "{{\"type\":\"agent_end\",\"messages\":\"{}\"}}\n",
        "x".repeat(MAX_LINE)
    );
    let stream = format!("{huge}{{\"type\":\"agent_settled\"}}\n");
    let mut reader = EventReader::new(stream.as_bytes());
    assert_eq!(reader.next().await.unwrap(), Some(Event::AgentSettled));
    assert_eq!(reader.next().await.unwrap(), None);
}
