//! pi's side of the requests that the extension makes.

use pi_ext_sdk::prelude::*;

use super::{Answer, Pi};

impl Pi {
    pub(super) async fn serve(&mut self, method: &str, params: &Value) -> Value {
        match method {
            "session.getEntries" => json!(self.entries),
            "session.getBranch" => {
                self.branch_reads += 1;
                json!(self.branch())
            }
            "session.appendEntry" => {
                let (kind, data) = (&params["customType"], &params["data"]);
                self.add(json!({ "type": "custom", "customType": kind, "data": data }));
                Value::Null
            }
            "settings.get" => self.ayu.clone(),
            "ctx.isIdle" => json!(self.idle),
            "ui.notify" => {
                let text = |key: &str| params[key].as_str().unwrap().to_owned();
                self.notices.push((text("type"), text("message")));
                Value::Null
            }
            "ui.setStatus" => {
                self.until_status = None;
                self.statuses.push(params["text"].clone());
                Value::Null
            }
            "ui.setEditorText" => {
                self.editor = params["text"].as_str().map(str::to_owned);
                Value::Null
            }
            "ui.select" | "ui.confirm" => self.dialog(params),
            "pi.call" => {
                assert_eq!(params["method"], "navigateTree", "{params}");
                assert_eq!(params["args"][1], json!({ "summarize": false }));
                let target = params["args"][0].as_str().unwrap().to_owned();
                self.navigate(&target).await;
                json!({ "cancelled": false })
            }
            other => panic!("unexpected request {other}: {params}"),
        }
    }

    fn dialog(&mut self, params: &Value) -> Value {
        let title = params["title"].as_str().unwrap().to_owned();
        let options: Vec<String> = match &params["options"] {
            Value::Array(options) => options
                .iter()
                .map(|o| o.as_str().unwrap().to_owned())
                .collect(),
            _ => vec![params["message"].as_str().unwrap().to_owned()],
        };
        let answer = self.answers.pop_front();
        let answer = answer.unwrap_or_else(|| panic!("unexpected dialog {title}: {options:?}"));
        self.dialogs.push((title, options.clone()));
        if let Some(run) = &self.before_answer {
            run(self);
        }
        match answer {
            Answer::Pick(start) => {
                let option = options.iter().find(|option| option.starts_with(start));
                json!(option.unwrap_or_else(|| panic!("no option {start}: {options:?}")))
            }
            Answer::Dismiss => Value::Null,
            Answer::Yes => json!(true),
            Answer::No => json!(false),
        }
    }
}
