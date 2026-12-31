//! `--describe`: the `ext/rewind.json` settings and the `/rewind` command. Tests keep
//! `describe.json` equal to it.

use pi_ext_sdk::prelude::*;

pub const FILE: &str = "ext/rewind.json";

pub fn description() -> Description {
    let usage = Usage::new().panel().changes();
    let settings = Settings::file("settings", FILE, schema())
        .describe("Checkpoints of files, and when they are restored.")
        .project();
    Description::new()
        .usage(crate::NAME, usage)
        .settings(settings)
}

fn schema() -> Schema {
    let rewind = Schema::object()
        .title("Session tree")
        .prop("restoreOnTree", restore_on_tree());
    let checkpoint = Schema::object()
        .title("Checkpoints")
        .prop(
            "enabled",
            switch(
                "File checkpoints",
                true,
                "Off: /rewind restores only the chat.",
            ),
        )
        .prop(
            "autoCheckpoint",
            switch("New checkpoints", true, "Off: old checkpoints still work."),
        )
        .prop(
            "restoreOnResume",
            switch("Restore on resume", false, RESUME),
        )
        .prop("restoreOnFork", switch("Restore on fork", false, FORK))
        .prop("restoreOnClone", switch("Restore on clone", false, CLONE))
        .prop(
            "exclude",
            patterns("Exclude", EXCLUDE, ["*.csv", "/recordings/"]),
        )
        .prop(
            "include",
            patterns("Include", INCLUDE, [".env", "dist/config.json"]),
        )
        .prop(
            "maxFileMB",
            Schema::number()
                .title("Largest file (MB)")
                .describe("Checkpoints leave larger files out.")
                .min(1)
                .default(256)
                .examples([json!(256)]),
        )
        .prop(
            "stageBudgetSeconds",
            Schema::number()
                .title("Longest wait (s)")
                .describe("How long a tool waits for a checkpoint. After that the turn has none.")
                .min(0)
                .max(3600)
                .default(10),
        )
        .prop(
            "gitTimeoutSeconds",
            Schema::number()
                .title("Git time limit (s)")
                .describe("For git when it reads checkpoints of old releases.")
                .min(1)
                .max(86_400)
                .default(120)
                .examples([json!(120)]),
        );
    Schema::object()
        .prop("rewind", rewind)
        .prop("checkpoint", checkpoint)
}

const RESUME: &str = "Restores the files of the end of the session when you switch to it.";
const FORK: &str = "Restores the files at the message that you fork from.";
const CLONE: &str = "Restores the files of the end of the copy when you clone a session.";
const EXCLUDE: &str = "gitignore patterns of files that checkpoints leave out.";
const INCLUDE: &str =
    "gitignore patterns of files that checkpoints have although they are excluded.";

fn switch(title: &str, default: bool, help: &str) -> Schema {
    Schema::boolean()
        .title(title)
        .describe(help)
        .default(default)
}

fn patterns(title: &str, help: &str, examples: [&str; 2]) -> Schema {
    Schema::array(
        Schema::string()
            .min_length(1)
            .examples([json!(examples[0])]),
    )
    .title(title)
    .describe(help)
    .default(json!([]))
    .examples([json!(examples)])
}

fn restore_on_tree() -> Schema {
    Schema::choice_described(&[
        ("ask", "Ask when files would change"),
        ("always", "Restore without a question"),
        ("never", "Leave the files alone"),
    ])
    .title("Files on a move in /tree")
    .describe("What to do with the files when you go to another message.")
    .default("ask")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, Layer, Scope, merge};
    use pi_ext_sdk::schema;

    #[test]
    fn describe_json_is_current() {
        pi_ext_sdk::describe::assert_current(
            &description(),
            concat!(env!("CARGO_MANIFEST_DIR"), "/describe.json"),
            include_str!("../describe.json"),
        );
        pi_ext_sdk::describe::check(&crate::extension()).unwrap();
    }

    fn parse(value: Value) -> (Config, Vec<String>) {
        merge(&[Layer {
            name: "x".to_owned(),
            value,
            scope: Scope::Full,
        }])
    }

    fn defaults(schema: &Value) -> Value {
        match schema.get("properties").and_then(Value::as_object) {
            Some(properties) => properties
                .iter()
                .map(|(key, schema)| (key.clone(), defaults(schema)))
                .collect(),
            None => schema["default"].clone(),
        }
    }

    #[test]
    fn the_schema_agrees_with_the_parser() {
        let schema = schema().into_value();
        assert_eq!(parse(defaults(&schema)), (Config::default(), Vec::new()));
        let (_, warnings) = parse(schema::sample(&schema).unwrap());
        assert_eq!(warnings, Vec::<String>::new());
        for wrong in [
            json!({ "checkpoint": { "enabled": 1 } }),
            json!({ "checkpoint": { "exclude": "x" } }),
            json!({ "checkpoint": { "maxFileMB": -1 } }),
            json!({ "checkpoint": { "stageBudgetSeconds": -1 } }),
            json!({ "rewind": { "restoreOnTree": "x" } }),
        ] {
            assert!(!schema::validate(&schema, &wrong).is_empty(), "{wrong}");
            assert_eq!(parse(wrong).1.len(), 1);
        }
    }
}
