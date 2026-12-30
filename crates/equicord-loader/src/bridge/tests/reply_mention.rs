use super::*;

#[test]
fn no_reply_mention_sets_the_toggle_when_a_reply_opens_and_leaves_what_is_sent_alone() {
    static ASKING: Mutex<Vec<bool>> = Mutex::new(Vec::new());
    let mut rig = Rig::new();
    plugins::natives::register("askBeforeReply", |args| {
        ASKING
            .lock()
            .unwrap()
            .push(args[0].as_bool().ok_or("expected a boolean")?);
        Ok(Value::Null)
    });
    let ready = json!({
        "user": { "id": "100" },
        "guilds": [{ "id": "7200", "channels": [{ "id": "7201", "type": 0, "name": "general" }],
            "members": [{ "user": { "id": "300" }, "roles": ["900"] }] }],
        "private_channels": [{ "id": "7202", "type": 1, "recipients": [{ "id": "200" }] }],
    })
    .to_string();
    crate::api::state::ingest("READY", &ready);
    settings_model::put("plugins.NoReplyMention.userList", json!("200"));
    settings_model::put("plugins.NoReplyMention.roleList", json!("900"));
    settings_model::put("plugins.NoReplyMention.shouldPingListed", json!(true));
    rig.builtin("NoReplyMention");
    rig.after("READY", &ready);

    let open = |rig: &mut Rig, channel: &str, author: &str, mention: bool, show_toggle: bool| {
        let reply = json!({
            "channel_id": channel, "message_id": "7210", "author_id": author,
            "mention": mention, "show_toggle": show_toggle,
        });
        match rig.before("equicord:reply-before", &reply.to_string()) {
            Some(Verdict::Replace(answer)) => {
                let answer: Value = serde_json::from_str(&answer).unwrap();
                Some((answer["mention"] == true, answer["show_toggle"] == true))
            }
            _ => None,
        }
    };
    // A listed user, a listed role, nobody listed, shift, and the user's own message.
    assert_eq!(open(&mut rig, "7201", "200", true, true), Some((true, true)));
    assert_eq!(open(&mut rig, "7201", "300", true, true), Some((true, true)));
    assert_eq!(open(&mut rig, "7201", "400", true, true), Some((false, true)));
    assert_eq!(open(&mut rig, "7201", "200", false, true), Some((false, true)));
    assert_eq!(open(&mut rig, "7201", "100", false, false), None);

    settings_model::set("plugins.NoReplyMention.inverseShiftReply", true);
    assert_eq!(open(&mut rig, "7201", "400", false, true), Some((true, true)));
    assert_eq!(open(&mut rig, "7201", "200", false, true), Some((false, true)));
    settings_model::set("plugins.NoReplyMention.inverseShiftReply", false);

    assert_eq!(open(&mut rig, "7202", "200", true, false), Some((true, true)));
    settings_model::set("plugins.NoReplyMention.dmMentionToggle", false);
    assert_eq!(open(&mut rig, "7202", "200", true, false), Some((true, false)));
    settings_model::set("plugins.NoReplyMention.dmMentionToggle", true);

    // The user turned the mention on for someone who is not listed.
    let request = json!({
        "method": "POST",
        "url": "/channels/7201/messages",
        "body": {
            "content": "yo",
            "message_reference": { "message_id": "7210" },
            "allowed_mentions": { "parse": ["users"], "replied_user": true }
        }
    });
    if let Some(Verdict::Replace(sent)) = rig.before("equicord:rest-before", &request.to_string()) {
        assert_eq!(serde_json::from_str::<Value>(&sent).unwrap()["body"], request["body"]);
    }

    rig.disable("NoReplyMention");
    assert_eq!(*ASKING.lock().unwrap(), [true, false]);
    for (key, value) in [
        ("userList", "1234567890123445,1234567890123445"),
        ("roleList", "1234567890123445,1234567890123445"),
    ] {
        settings_model::put(&format!("plugins.NoReplyMention.{key}"), json!(value));
    }
    plugins::unregister("NoReplyMention");
    plugins::natives::unregister("askBeforeReply");
}
