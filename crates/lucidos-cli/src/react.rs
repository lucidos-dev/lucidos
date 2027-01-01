use crate::http::{client, send_and_print, send_expect_json};
use crate::workspace::{BoxError, Workspace};
use serde_json::{json, Value};
use uuid::Uuid;

fn removal(list: &Value, emoji: &str) -> Result<Value, BoxError> {
    let target = list
        .get("current_target")
        .filter(|v| v.is_object())
        .ok_or("No current human message. Answer a reaction in text.")?;
    let group = list["reactions"]
        .as_array()
        .ok_or("Missing reactions")?
        .iter()
        .find(|row| row["mine"] == true && row["emoji"] == emoji && row["target"] == *target)
        .ok_or("You have no such reaction on this message.")?;
    Ok(json!({"reaction_event_ids": group["reaction_event_ids"]}))
}

pub(crate) fn run(ws: &Workspace, emoji: &str, remove: bool) -> Result<(), BoxError> {
    let thread: Uuid = std::env::var("LUCIDOS_THREAD_ID")
        .map_err(|_| "React from inside a Lucidos coding-agent session.")?
        .parse()?;
    let mut url = format!("{}/api/v1/threads/{thread}/reactions", ws.base_url());
    let http = client()?;
    let body = if remove {
        let list = send_expect_json("GET", &url, http.get(&url))?;
        url.push_str("/remove");
        removal(&list, emoji)?
    } else {
        json!({"emoji":emoji,"request_id":Uuid::new_v4().to_string()})
    };
    send_and_print("POST", &url, http.post(&url).json(&body))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn react_remove_only_names_own_current_group() {
        let list = json!({"current_target":{"turn_event_id":"a"},"reactions":[
            {"mine":true,"emoji":"👍","target":{"turn_event_id":"b"},"reaction_event_ids":[1]},
            {"mine":false,"emoji":"👍","target":{"turn_event_id":"a"},"reaction_event_ids":[2]},
            {"mine":true,"emoji":"👍","target":{"turn_event_id":"a"},"reaction_event_ids":[3]}
        ]});
        assert_eq!(
            removal(&list, "👍").unwrap(),
            json!({"reaction_event_ids":[3]})
        );
        assert!(removal(&list, "❤️").is_err());
    }
}
