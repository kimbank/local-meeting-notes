use crate::Result;

#[cfg(target_os = "macos")]
mod macos {
    use super::Result;
    use objc2::{rc::Retained, runtime::ProtocolObject};
    use objc2_app_kit::{NSPasteboard, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSString, NSURL};
    use std::io::Write;
    use std::process::{Command, Stdio};

    pub fn copy_file(path: &str) -> Result<()> {
        write(&NSPasteboard::generalPasteboard(), file_object(path))
    }

    pub fn copy_text(text: &str) -> Result<()> {
        let primary = write(
            &NSPasteboard::generalPasteboard(),
            ProtocolObject::from_retained(NSString::from_str(text)),
        );
        if primary.is_ok() {
            return Ok(());
        }
        copy_via_pbcopy(text).or(primary)
    }

    fn copy_via_pbcopy(text: &str) -> Result<()> {
        let mut child = Command::new("/usr/bin/pbcopy")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(text.as_bytes())?;
        }
        let status = child.wait()?;
        if !status.success() {
            return Err("pbcopy로 클립보드에 복사할 수 없습니다.".into());
        }
        Ok(())
    }

    pub(crate) fn file_object(path: &str) -> Retained<ProtocolObject<dyn NSPasteboardWriting>> {
        let url = NSURL::fileURLWithPath_isDirectory(&NSString::from_str(path), false);
        ProtocolObject::from_retained(url)
    }

    pub(crate) fn write(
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
}

pub fn copy_file(path: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::copy_file(path)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        Err("녹음 파일 복사는 macOS에서 지원합니다.".into())
    }
}

pub fn copy_text(text: &str) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::copy_text(text)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = text;
        Err("텍스트 클립보드 복사는 macOS에서 지원합니다.".into())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::macos::{file_object, write};
    use super::Result;
    use objc2::{runtime::ProtocolObject};
    use objc2_app_kit::{NSPasteboard, NSPasteboardTypeFileURL, NSPasteboardTypeString};
    use objc2_foundation::{NSString, NSURL};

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
