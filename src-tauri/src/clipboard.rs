use crate::Result;
use objc2::{rc::Retained, runtime::ProtocolObject};
use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
use objc2_foundation::{NSArray, NSString, NSURL};

pub fn copy_file(path: &str) -> Result<()> {
    write(&NSPasteboard::generalPasteboard(), file_object(path))
}

pub fn copy_text(text: &str) -> Result<()> {
    write(
        &NSPasteboard::generalPasteboard(),
        ProtocolObject::from_retained(NSString::from_str(text)),
    )
}

fn file_object(path: &str) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
    let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false);
    ProtocolObject::from_retained(url)
}

fn write(
    board: &NSPasteboard,
    item: Retained<ProtocolObject<dyn NSPasteboardWriting>>,
) -> Result<()> {
    let objects = NSArray::from_retained_slice(&[item]);
    board.clearContents();
    if !board.writeObjects(&objects) {
        return Err("클립보드에 복사할 수 없습니다.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_app_kit::{NSPasteboardTypeFileURL, NSPasteboardTypeString};

    #[test]
    #[ignore = "requires a macOS pasteboard session"]
    fn writes_finder_file_urls_and_korean_text_to_the_pasteboard() -> Result<()> {
        let board = NSPasteboard::pasteboardWithUniqueName();
        let file = tempfile::Builder::new()
            .prefix("회의 ")
            .suffix(".wav")
            .tempfile()?;
        let path = file.path().to_str().unwrap();
        write(&board, file_object(path))?;
        let url = board
            .stringForType(unsafe { NSPasteboardTypeFileURL })
            .ok_or("missing file URL")?;
        let expected = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false);
        assert_eq!(
            url.to_string(),
            expected.absoluteString().unwrap().to_string()
        );

        let text = "**[결정]**\n- 출시 일정 확정";
        write(
            &board,
            ProtocolObject::from_retained(NSString::from_str(text)),
        )?;
        let copied = board
            .stringForType(unsafe { NSPasteboardTypeString })
            .ok_or("missing text")?;
        assert_eq!(copied.to_string(), text);
        Ok(())
    }
}
