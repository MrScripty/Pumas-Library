//! The `multipart/form-data` body of a `trellis-server` `POST /generate`
//! (RFC 7578): one `image` file part and text fields.
//!
//! Field names and values are Pumas's own (the adapter's option spellings
//! and decimal numbers), never caller text. The boundary is random and is
//! checked against the payload before use.

/// A request body and its `content-type` header value.
#[derive(Debug)]
pub(crate) struct Multipart {
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Build the body. `boundary` must be 1-70 characters of RFC 2046's
/// `bchars` without spaces; the caller passes a fresh random token.
pub(crate) fn form(
    boundary: &str,
    image: (&str, &str, &[u8]),
    fields: &[(&'static str, String)],
) -> Result<Multipart, String> {
    let token = |text: &str| {
        !text.is_empty()
            && text
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    if boundary.len() > 70 || !token(boundary) {
        return Err("the multipart boundary is not a token".into());
    }
    let (file_name, media_type, bytes) = image;
    if !token(file_name) || !media_type.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("the image part's name or media type is not a token".into());
    }
    if fields
        .iter()
        .any(|(name, value)| !token(name) || !value.bytes().all(|b| b.is_ascii_graphic()))
    {
        return Err("a multipart field is not plain ASCII".into());
    }
    let delimiter = format!("--{boundary}");
    if bytes
        .windows(delimiter.len())
        .any(|window| window == delimiter.as_bytes())
    {
        return Err("the image contains the multipart boundary".into());
    }
    let mut body = Vec::with_capacity(bytes.len() + 256 * (fields.len() + 1));
    body.extend_from_slice(
        format!(
            "{delimiter}\r\ncontent-disposition: form-data; name=\"image\"; filename=\"{file_name}\"\r\ncontent-type: {media_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(bytes);
    body.extend_from_slice(b"\r\n");
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "{delimiter}\r\ncontent-disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("{delimiter}--\r\n").as_bytes());
    Ok(Multipart {
        content_type: format!("multipart/form-data; boundary={boundary}"),
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_an_image_part_and_text_fields() {
        let form = form(
            "pumas-0123abcd",
            ("input.png", "image/png", b"\x89PNG data"),
            &[("seed", "42".into()), ("resolution", "1024".into())],
        )
        .unwrap();
        assert_eq!(
            form.content_type,
            "multipart/form-data; boundary=pumas-0123abcd"
        );
        let text = String::from_utf8_lossy(&form.body);
        assert!(text.starts_with("--pumas-0123abcd\r\ncontent-disposition: form-data; name=\"image\"; filename=\"input.png\"\r\ncontent-type: image/png\r\n\r\n\u{FFFD}PNG data\r\n"));
        assert!(text.contains("name=\"seed\"\r\n\r\n42\r\n"));
        assert!(text.ends_with("--pumas-0123abcd--\r\n"));
    }

    #[test]
    fn refuses_a_boundary_inside_the_image_and_unsafe_values() {
        assert!(form("b", ("i.png", "image/png", b"x--b y"), &[])
            .unwrap_err()
            .contains("boundary"));
        assert!(form("a b", ("i.png", "image/png", b""), &[]).is_err());
        assert!(form(
            "b",
            ("i.png", "image/png", b""),
            &[("seed", "1\r\nx".into())]
        )
        .is_err());
        assert!(form("b", ("../i.png", "image/png", b""), &[]).is_err());
    }
}
