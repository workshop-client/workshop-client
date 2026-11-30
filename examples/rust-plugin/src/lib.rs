use workshop_sdk::{
    host,
    serde_json::{Value, json},
};

workshop_sdk::event_plugin!(handle);

fn handle(event: Value) -> Value {
    match event["type"].as_str() {
        Some("settings") => json!([{
            "key": "enabled",
            "title": "Enable greeting",
            "description": "Allow this plugin to store a greeting when it starts.",
            "default": true
        }]),
        Some("initialize") => {
            let enabled = host::settings()
                .ok()
                .and_then(|settings| settings.get("enabled").copied())
                .unwrap_or(true);
            if enabled {
                let _ = host::storage_set("greeting", json!("Hello from Workshop!"));
            }
            Value::Null
        }
        _ => Value::Null,
    }
}
