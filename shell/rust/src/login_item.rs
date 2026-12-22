use objc2::{
    class, msg_send,
    rc::Retained,
    runtime::{Bool, NSObject},
};
use objc2_foundation::NSError;

#[link(name = "ServiceManagement", kind = "framework")]
unsafe extern "C" {}

const ENABLED: isize = 1;

fn this_app() -> Retained<NSObject> {
    unsafe { msg_send![class!(SMAppService), mainAppService] }
}

/// Whether macOS opens this app at login. Only an app bundle has a login item.
pub fn is_on() -> bool {
    let status: isize = unsafe { msg_send![&*this_app(), status] };
    status == ENABLED
}

pub fn turn(on: bool) -> Result<(), String> {
    if on == is_on() {
        return Ok(());
    }
    let app = this_app();
    let mut error: Option<Retained<NSError>> = None;
    let done: Bool = if on {
        unsafe { msg_send![&*app, registerAndReturnError: &mut error] }
    } else {
        unsafe { msg_send![&*app, unregisterAndReturnError: &mut error] }
    };
    if done.as_bool() {
        return Ok(());
    }
    Err(error.map_or_else(
        || "macOS did not change the login item".to_owned(),
        |error| error.localizedDescription().to_string(),
    ))
}
