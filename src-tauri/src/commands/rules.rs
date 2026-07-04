use crate::error::{Error, Result};
use crate::models::{ClassificationRule, ClassificationRuleInput};

#[tauri::command]
pub async fn list_rules() -> Result<Vec<ClassificationRule>> {
    // TODO: read from rules table.
    Ok(Vec::new())
}

#[tauri::command]
pub async fn save_rule(rule: ClassificationRuleInput) -> Result<ClassificationRule> {
    let _ = rule;
    // TODO: validate (compile regex via rules::CompiledRule), insert/update.
    Err(Error::NotImplemented("rule persistence"))
}

#[tauri::command]
pub async fn delete_rule(id: i64) -> Result<()> {
    let _ = id;
    Err(Error::NotImplemented("rule deletion"))
}
