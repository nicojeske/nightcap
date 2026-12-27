//! Valve's binary KeyValues (shortcuts.vdf, the stats files): `type, key, value` entries, where a subtree
//! (type 0) runs to an end byte (8). The files are Steam's but are read as untrusted: anything unexpected
//! makes the whole file unparseable.

/// How deep subtrees may nest (Steam's files have a handful of levels).
const MAX_DEPTH: usize = 16;

pub enum Value {
    Tree(Vec<(String, Value)>),
    Str(String),
    Int(i32),
    Other,
}

impl Value {
    pub fn tree(&self) -> Option<&[(String, Value)]> {
        match self {
            Value::Tree(t) => Some(t),
            _ => None,
        }
    }

    pub fn str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn int(&self) -> Option<i32> {
        match self {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
}

/// The entries of a binary KeyValues file.
pub fn parse(data: &[u8]) -> Option<Vec<(String, Value)>> {
    let mut at = 0;
    tree(data, &mut at, 0)
}

fn tree(data: &[u8], at: &mut usize, depth: usize) -> Option<Vec<(String, Value)>> {
    let mut out = vec![];
    loop {
        let kind = *data.get(*at)?;
        *at += 1;
        if kind == 8 {
            return Some(out);
        }
        let key = cstr(data, at)?;
        let value = match kind {
            0 if depth < MAX_DEPTH => Value::Tree(tree(data, at, depth + 1)?),
            1 => Value::Str(cstr(data, at)?),
            2 => Value::Int(i32::from_le_bytes(take(data, at)?)),
            3 => take::<4>(data, at).map(|_| Value::Other)?,
            7 => take::<8>(data, at).map(|_| Value::Other)?,
            _ => return None,
        };
        out.push((key, value));
    }
}

fn cstr(data: &[u8], at: &mut usize) -> Option<String> {
    let rest = data.get(*at..)?;
    let end = rest.iter().position(|&b| b == 0)?;
    *at += end + 1;
    Some(String::from_utf8_lossy(&rest[..end]).into_owned())
}

fn take<const N: usize>(data: &[u8], at: &mut usize) -> Option<[u8; N]> {
    let bytes = data.get(*at..*at + N)?.try_into().ok()?;
    *at += N;
    Some(bytes)
}
