//! Small frequent edits must not touch the history they skip.
use super::*;

#[test]
fn scoped_edits_keep_all_other_history_and_later_reads_see_them() {
    let log = |id: &str| json!({"id":id,"sessionId":"s","hostId":"a","hostLabel":"alpha","hostname":"alpha.invalid","username":"root",
        "protocol":"ssh","startTime":1,"localUsername":"u","localHostname":"pc","saved":false,"future":[7]});
    let logs = json!([log("one"), log("two")]);
    let shell = json!([{"id":"c","command":"uptime","hostId":"a","hostLabel":"alpha","sessionId":"s","timestamp":1,"future":true}]);
    let commands = json!({"version":1,"clearGeneration":4,"entries":[
        {"command":"uptime","hostId":"a","os":"linux","frequency":3,"lastUsedAt":9,"future":1}]});
    let fixture = seed_tests::SeedFixture::new(&[
        ("netcatty_hosts_v1", r#"[{"id":"a","label":"alpha","hostname":"alpha.invalid"}]"#),
        ("netcatty_connection_logs_v1", &logs.to_string()), ("netcatty_shell_history_v1", &shell.to_string()),
        ("netcatty:commandHistory", &commands.to_string()), ("netcatty_manual_forward_ids_v1", r#"["f"]"#),
    ]);
    let read = |store: &FileVaultStore, name: &str| -> Value {
        serde_json::from_str(&store.desktop.as_ref().unwrap().db.read(name).unwrap().unwrap()).unwrap()
    };
    let check = |store: &FileVaultStore| {
        assert_eq!(read(store, "netcatty_shell_history_v1"), shell);
        assert_eq!(read(store, "netcatty:commandHistory"), commands);
        assert_eq!(read(store, "netcatty_manual_forward_ids_v1"), json!(["f"]));
    };
    {
        let store = fixture.store();
        let whole = store.load_snapshot().unwrap();
        assert_eq!((whole.connection_logs.len(), whole.shell_history.len()), (2, 1));
        store.edit_scope(EditScope::Vault, |s| { s.payload.hosts[0].last_connected_at = Some(5); Ok(()) }).unwrap();
        assert_eq!(read(&store, "netcatty_connection_logs_v1"), logs);
        check(&store);
        store.edit_scope(EditScope::ConnectionLogs, |s| { s.connection_logs.remove(1); Ok(()) }).unwrap();
        assert_eq!(store.load_snapshot().unwrap().connection_logs.len(), 1);
        check(&store);
        assert!(store.edit_scope(EditScope::Vault, |s| { s.payload.hosts.clear(); Err(invalid()) }).is_err());
    }
    // What the next launch reads from disk, not what this one remembers.
    let store = fixture.store();
    check(&store);
    let whole = store.load_snapshot().unwrap();
    assert_eq!(whole.payload.hosts[0].last_connected_at, Some(5));
    assert_eq!((whole.connection_logs.len(), whole.connection_logs[0].id.as_str()), (1, "one"));
}
