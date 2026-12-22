use block2::RcBlock;
use objc2::{class, msg_send, runtime::Bool};
use objc2_foundation::{NSString, ns_string};

#[link(name = "AVFoundation", kind = "framework")]
unsafe extern "C" {}

/// AVMediaTypeAudio.
fn audio() -> &'static NSString {
    ns_string!("soun")
}

/// What macOS lets this app do with the microphone, in the desktop app's words.
pub fn status() -> &'static str {
    let status: isize =
        unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: audio()] };
    match status {
        0 => "not-determined",
        1 => "restricted",
        2 => "denied",
        3 => "granted",
        _ => "unknown",
    }
}

/// macOS asks the person once and answers from then on. An app without a usage description would be ended for asking.
pub fn request(answer: impl Fn(bool) + 'static) {
    let answered = RcBlock::new(move |granted: Bool| answer(granted.as_bool()));
    let _: () = unsafe {
        msg_send![class!(AVCaptureDevice), requestAccessForMediaType: audio(), completionHandler: &*answered]
    };
}
