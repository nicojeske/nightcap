//! The fenced example blocks of docs/format.md, which the writer is tested against.

pub fn example(after: &str, lang: &str) -> String {
    let doc = include_str!("../../../../docs/format.md");
    let example = &doc[doc.find("## Example").expect("no Example section")..];
    let example = &example[example.find(after).expect("no such example")..];
    let start = example.find(&format!("```{lang}\n")).expect("no fence") + lang.len() + 4;
    let len = example[start..].find("\n```").expect("unclosed fence");
    example[start..start + len].to_string()
}
