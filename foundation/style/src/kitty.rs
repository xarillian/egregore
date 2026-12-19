//! Kitty graphics protocol messages: the support query, and sending the composition behind the text.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// The id the interface gives its one image, so a later message can replace or delete it.
const IMAGE_ID: u32 = 4271;
/// A z-index from -1,073,741,824 to -1 draws the image over cell backgrounds and under text. The cells carry the ground
/// colour, which Herdr extends into the pane's padding, and the image leaves its ground transparent so chips show.
const BEHIND: i64 = -1;
/// Base64 bytes per message, the most the protocol allows in one.
const CHUNK: usize = 4096;

/// Asks whether the terminal shows Kitty images, with a one-pixel image the terminal checks and drops.
pub const QUERY: &str = "\x1b_Gi=31,s=1,v=1,a=q,t=d,f=24;AAAA\x1b\\";

/// Returns the messages that put `rgba`, `width` by `height` pixels, behind the text from the top-left cell over
/// `cols` by `rows` cells. The terminal scales the image to that rectangle, and `q=2` keeps it from answering, so no
/// reply lands in the input. The cursor is saved and put back around the image.
#[must_use]
pub fn place(rgba: &[u8], width: u32, height: u32, cols: u16, rows: u16) -> String {
    let encoded = STANDARD.encode(rgba);
    let chunks: Vec<&[u8]> = encoded.as_bytes().chunks(CHUNK).collect();
    let mut out = String::from("\x1b7\x1b[1;1H");
    for (index, chunk) in chunks.iter().enumerate() {
        let more = u8::from(index + 1 < chunks.len());
        let data = String::from_utf8_lossy(chunk);
        if index == 0 {
            out.push_str(&format!(
                "\x1b_Ga=T,f=32,s={width},v={height},i={IMAGE_ID},c={cols},r={rows},z={BEHIND},C=1,q=2,m={more};{data}\x1b\\"
            ));
        } else {
            out.push_str(&format!("\x1b_Gm={more};{data}\x1b\\"));
        }
    }
    out.push_str("\x1b8");
    out
}

/// Returns the message that deletes the image and frees its data.
#[must_use]
pub fn delete() -> String {
    format!("\x1b_Ga=d,d=I,i={IMAGE_ID},q=2\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::place;

    #[test]
    fn a_large_image_is_sent_in_chunks_with_only_the_last_closing_the_transfer() {
        // Setup
        let rgba = vec![0x7F; 64 * 64 * 4];

        // Execute
        let message = place(&rgba, 64, 64, 10, 5);

        // Assert
        let parts: Vec<&str> = message.split("\x1b_G").skip(1).collect();
        assert!(parts.len() > 1, "{}", parts.len());
        assert!(parts[0].starts_with("a=T,f=32,s=64,v=64,i=4271,c=10,r=5,z=-1,C=1,q=2,m=1;"), "{}", parts[0]);
        assert!(parts[1..parts.len() - 1].iter().all(|part| part.starts_with("m=1;")));
        assert!(parts[parts.len() - 1].starts_with("m=0;"));
    }
}
