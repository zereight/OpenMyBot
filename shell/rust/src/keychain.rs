use std::path::Path;

pub fn safe_storage_password(user_data: &Path) -> Result<Vec<u8>, String> {
    let app = user_data
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("the user data folder has no name to find its keychain item by")?;
    security_framework::passwords::get_generic_password(
        &format!("{app} Safe Storage"),
        &format!("{app} Key"),
    )
    .map_err(|error| format!("the keychain did not give the store's key: {error}"))
}
