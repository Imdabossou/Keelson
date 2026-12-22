//! A small PDF writer. Enough for business documents: text in the standard Helvetica fonts, rules, and one JPEG logo.
//! Standard fonts mean nothing is embedded and files stay small. They cover Western European text only.

const H: [u16; 95] = [278,278,355,556,556,889,667,191,333,333,389,584,278,333,278,278,556,556,556,556,556,556,556,556,556,556,278,278,584,584,584,556,1015,667,667,722,722,667,611,778,722,278,500,667,556,833,722,778,667,778,722,667,611,722,667,944,667,667,611,278,278,278,469,556,333,556,556,500,556,556,278,556,556,222,222,500,222,833,556,556,556,556,333,500,278,556,500,722,500,500,500,334,260,334,584];
const B: [u16; 95] = [278,333,474,556,556,889,722,238,333,333,389,584,278,333,278,278,556,556,556,556,556,556,556,556,556,556,333,333,584,584,584,611,975,722,722,722,722,667,611,778,722,278,556,722,611,833,722,778,667,778,722,667,611,722,667,944,667,667,611,333,278,333,584,556,333,556,611,556,611,556,333,611,611,278,278,556,278,889,611,611,611,611,389,556,333,611,556,778,556,556,500,389,280,389,584];

/// The plain letter for each of Latin Extended-A, U+0100 to U+017F: Polish, Czech, Hungarian, Turkish, Baltic and more.
const LATIN_A: &[u8; 128] = b"AaAaAaCcCcCcCcDdDdEeEeEeEeEeGgGgGgGgHhHhIiIiIiIiIiIiJjKkkLlLlLlLlLlNnNnNnnNnOoOoOoOoRrRrRrSsSsSsSsTtTtTtUuUuUuUuUuUuWwYyYZzZzZzs";

/// Letters the standard fonts lack print as the plain letter beneath: Lukasz for Łukasz, never ?ukasz. Alphabets with no
/// Latin letter beneath them print as a question mark rather than breaking the file.
fn winansi(s: &str) -> Vec<u8> {
    s.chars()
        .map(|c| match c as u32 {
            0x0160 => 0x8a,
            0x0161 => 0x9a,
            0x0152 => 0x8c,
            0x0153 => 0x9c,
            0x017d => 0x8e,
            0x017e => 0x9e,
            0x0178 => 0x9f,
            0x2022 => 0x95,
            0x2122 => 0x99,
            0x0100..=0x017f => LATIN_A[(c as u32 - 0x100) as usize],
            0x0218 => b'S',
            0x0219 => b's',
            0x021a => b'T',
            0x021b => b't',
            0x2010 | 0x2011 | 0x2212 => b'-',
            0x2009 | 0x202f => b' ',
            0x20..=0x7e | 0xa0..=0xff => c as u32 as u8,
            0x20ac => 0x80,
            0x2018 => 0x91,
            0x2019 => 0x92,
            0x201c => 0x93,
            0x201d => 0x94,
            0x2013 => 0x96,
            0x2014 => 0x97,
            0x2026 => 0x85,
            _ => b'?',
        })
        .collect()
}

pub fn width(s: &str, size: f32, bold: bool) -> f32 {
    let t = if bold { &B } else { &H };
    winansi(s).iter().map(|b| if (32..127).contains(b) { t[(*b - 32) as usize] as f32 } else { 556.0 }).sum::<f32>() * size / 1000.0
}

/// Breaks text into lines that fit. A word too long for a line is cut.
pub fn wrap(s: &str, max: f32, size: f32, bold: bool) -> Vec<String> {
    let mut out = vec![];
    for para in s.split('\n') {
        let mut line = String::new();
        for word in para.split_whitespace() {
            let candidate = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
            if width(&candidate, size, bold) <= max {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            let mut piece = String::new();
            for ch in word.chars() {
                piece.push(ch);
                if width(&piece, size, bold) > max {
                    let last = piece.pop().expect("just pushed");
                    out.push(std::mem::take(&mut piece));
                    piece.push(last);
                }
            }
            line = piece;
        }
        out.push(line);
    }
    out
}

pub struct Jpeg {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub components: u8,
}

/// Reads a JPEG's size from its frame header. Refuses anything else.
pub fn read_jpeg(data: &[u8]) -> Option<Jpeg> {
    if data.len() < 4 || data[0] != 0xff || data[1] != 0xd8 {
        return None;
    }
    let mut i = 2;
    while i + 9 < data.len() {
        if data[i] != 0xff {
            return None;
        }
        let marker = data[i + 1];
        if marker == 0xff {
            i += 1;
            continue;
        }
        let len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
        if (0xc0..=0xc2).contains(&marker) {
            let height = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
            let width = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
            let components = data[i + 9];
            if width == 0 || height == 0 || !matches!(components, 1 | 3) {
                return None;
            }
            return Some(Jpeg { data: data.to_vec(), width, height, components });
        }
        if len < 2 {
            return None;
        }
        i += 2 + len;
    }
    None
}

#[derive(Default)]
pub struct Pdf {
    pages: Vec<Vec<u8>>,
    logo: Option<Jpeg>,
    title: String,
    /// The page's width and height, when it isn't an upright A4 sheet.
    size: Option<(f32, f32)>,
    /// A page that numbers itself where its own design says, so none is added.
    plain: bool,
}

pub const PAGE_W: f32 = 595.0;
pub const PAGE_H: f32 = 842.0;

impl Pdf {
    pub fn new(title: &str) -> Self {
        Pdf { pages: vec![vec![]], logo: None, title: title.to_string(), size: None, plain: false }
    }

    /// A page of a given size with nothing on it but what is drawn: no page numbers are added.
    pub fn sized(title: &str, width: f32, height: f32) -> Self {
        Pdf { pages: vec![vec![]], logo: None, title: title.to_string(), size: Some((width, height)), plain: true }
    }

    fn height(&self) -> f32 {
        self.size.map_or(PAGE_H, |s| s.1)
    }

    pub fn set_logo(&mut self, j: Jpeg) {
        self.logo = Some(j);
    }

    pub fn new_page(&mut self) {
        self.pages.push(vec![]);
    }

    fn out(&mut self) -> &mut Vec<u8> {
        self.pages.last_mut().expect("always one page")
    }

    /// Positions count from the top left, as people think of a page.
    pub fn text(&mut self, x: f32, y: f32, s: &str, size: f32, bold: bool) {
        let hex: String = winansi(s).iter().map(|b| format!("{b:02X}")).collect();
        let f = if bold { "F2" } else { "F1" };
        let cmd = format!("BT /{f} {size} Tf {x:.2} {:.2} Td <{hex}> Tj ET\n", self.height() - y);
        self.out().extend_from_slice(cmd.as_bytes());
    }

    pub fn text_right(&mut self, right: f32, y: f32, s: &str, size: f32, bold: bool) {
        self.text(right - width(s, size, bold), y, s, size, bold);
    }

    pub fn line(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, weight: f32) {
        let cmd = format!("{weight} w {x1:.2} {:.2} m {x2:.2} {:.2} l S\n", self.height() - y1, self.height() - y2);
        self.out().extend_from_slice(cmd.as_bytes());
    }

    /// Draws the logo with its top left at (x, y), scaled to fit a box and keeping its shape. Returns the height used.
    pub fn logo(&mut self, x: f32, y: f32, max_w: f32, max_h: f32) -> f32 {
        let Some(j) = &self.logo else { return 0.0 };
        let scale = (max_w / j.width as f32).min(max_h / j.height as f32);
        let (w, h) = (j.width as f32 * scale, j.height as f32 * scale);
        let cmd = format!("q {w:.2} 0 0 {h:.2} {x:.2} {:.2} cm /Im1 Do Q\n", self.height() - y - h);
        self.out().extend_from_slice(cmd.as_bytes());
        h
    }

    pub fn has_logo(&self) -> bool {
        self.logo.is_some()
    }

    /// Writes the file. Page numbers go on last, once the total is known.
    pub fn finish(mut self) -> Vec<u8> {
        let total = self.pages.len();
        let (page_w, page_h) = self.size.unwrap_or((PAGE_W, PAGE_H));
        for i in 0..if self.plain { 0 } else { total } {
            let label = format!("Page {} of {total}", i + 1);
            let x = PAGE_W - 40.0 - width(&label, 8.0, false);
            let hex: String = winansi(&label).iter().map(|b| format!("{b:02X}")).collect();
            let cmd = format!("BT /F1 8 Tf {x:.2} 24 Td <{hex}> Tj ET\n");
            self.pages[i].extend_from_slice(cmd.as_bytes());
        }
        let mut objects: Vec<Vec<u8>> = vec![];
        let first_page = if self.logo.is_some() { 7 } else { 6 };
        let kids: String = (0..total).map(|i| format!("{} 0 R", first_page + i * 2)).collect::<Vec<_>>().join(" ");
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {total} >>").into_bytes());
        objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec());
        objects.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica-Bold /Encoding /WinAnsiEncoding >>".to_vec());
        let title_hex: String = winansi(&self.title).iter().map(|b| format!("{b:02X}")).collect();
        objects.push(format!("<< /Title <{title_hex}> /Producer (Keelson) >>").into_bytes());
        let mut xobject = String::new();
        if let Some(j) = &self.logo {
            let space = if j.components == 1 { "/DeviceGray" } else { "/DeviceRGB" };
            let mut o = format!("<< /Type /XObject /Subtype /Image /Width {} /Height {} /ColorSpace {space} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n", j.width, j.height, j.data.len()).into_bytes();
            o.extend_from_slice(&j.data);
            o.extend_from_slice(b"\nendstream");
            objects.push(o);
            xobject = "/XObject << /Im1 6 0 R >> ".into();
        }
        for (i, page) in self.pages.iter().enumerate() {
            let content_id = first_page + i * 2 + 1;
            objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w} {page_h}] /Contents {content_id} 0 R /Resources << {xobject}/Font << /F1 3 0 R /F2 4 0 R >> >> >>").into_bytes());
            let mut c = format!("<< /Length {} >>\nstream\n", page.len()).into_bytes();
            c.extend_from_slice(page);
            c.extend_from_slice(b"\nendstream");
            objects.push(c);
        }
        let mut out = b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n".to_vec();
        let mut offsets = vec![];
        for (i, o) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for off in offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R /Info 5 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_the_fonts_lack_print_as_the_nearest_one() {
        let said = |s: &str| winansi(s).iter().map(|b| *b as char).collect::<String>();
        assert_eq!(said("Łukasz Żółć"), "Lukasz Z\u{f3}lc");
        assert_eq!(said("Dvořák Ångström Őry Işık Țîru"), "Dvor\u{e1}k \u{c5}ngstr\u{f6}m Ory Isik T\u{ee}ru");
        assert_eq!(winansi("Šž€"), [0x8a, 0x9e, 0x80], "these it has");
        assert_eq!(said("Ж"), "?");
    }

    #[test]
    fn measures_and_wraps() {
        assert!((width("A", 10.0, false) - 6.67).abs() < 0.01);
        assert!(width("Hello", 10.0, true) > width("Hello", 10.0, false));
        assert_eq!(wrap("one two three", width("one two", 10.0, false) + 0.1, 10.0, false), vec!["one two", "three"]);
        assert_eq!(wrap("first\nsecond", 500.0, 10.0, false), vec!["first", "second"]);
        let long = wrap("averyveryverylongwordindeed", 40.0, 10.0, false);
        assert!(long.len() > 1 && long.iter().all(|l| width(l, 10.0, false) <= 40.0 + 7.0));
    }

    #[test]
    fn text_cannot_break_out_of_the_file_structure() {
        let mut p = Pdf::new("T");
        p.text(10.0, 10.0, ") Tj ET (evil) ~ £5 €9 日本", 10.0, false);
        let f = p.finish();
        let s = String::from_utf8_lossy(&f);
        assert!(!s.contains("evil"), "text goes in as hex");
        assert!(s.contains("A3"), "pound sign in Windows-1252");
    }

    #[test]
    fn cross_reference_table_points_at_every_object() {
        let mut p = Pdf::new("T");
        p.text(10.0, 10.0, "hello", 10.0, false);
        p.new_page();
        p.line(0.0, 0.0, 10.0, 10.0, 1.0);
        let f = p.finish();
        // Offsets are in bytes, and the file holds binary, so read it one byte to one character.
        let s: Vec<u8> = f.clone();
        let text: String = s.iter().map(|b| if b.is_ascii() { *b as char } else { '#' }).collect();
        assert!(text.contains("/Count 2"));
        let xref_at: usize = text.rsplit("startxref\n").next().unwrap().lines().next().unwrap().parse().unwrap();
        assert!(text[xref_at..].starts_with("xref\n"));
        for (i, line) in text[xref_at..].lines().skip(3).take_while(|l| l.ends_with(" n ")).enumerate() {
            let off: usize = line[..10].parse().unwrap();
            assert!(text[off..].starts_with(&format!("{} 0 obj", i + 1)), "object {}", i + 1);
        }
    }

    #[test]
    fn jpeg_headers() {
        let mut j = vec![0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 20, 0, 40, 3, 0, 0, 0, 0];
        let r = read_jpeg(&j).unwrap();
        assert_eq!((r.width, r.height, r.components), (40, 20, 3));
        j[0] = 0;
        assert!(read_jpeg(&j).is_none());
        assert!(read_jpeg(b"\x89PNG\r\n").is_none());
        assert!(read_jpeg(&[]).is_none());
    }
}
