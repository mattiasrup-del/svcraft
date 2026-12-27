//! Block names and properties to state ids, from data/blocks.json.
use std::collections::HashMap;
use std::io;
use std::path::Path;
use vc_core::StateId;

pub struct States {
    /// "minecraft:oak_log[axis=y]" (properties sorted by name) to id.
    by_key: HashMap<String, StateId>,
    default: HashMap<String, StateId>,
    pub count: usize,
}

fn key(name: &str, props: &mut [(&str, &str)]) -> String {
    props.sort_unstable();
    let mut k = String::from(name);
    for (p, v) in props {
        k.push(';');
        k.push_str(p);
        k.push('=');
        k.push_str(v);
    }
    k
}

impl States {
    pub fn load(blocks_json: &Path) -> io::Result<States> {
        let v: serde_json::Value = serde_json::from_slice(&std::fs::read(blocks_json)?)?;
        let mut s = States { by_key: HashMap::new(), default: HashMap::new(), count: 0 };
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "unexpected blocks.json layout");
        for (name, block) in v.as_object().ok_or_else(bad)? {
            for st in block["states"].as_array().ok_or_else(bad)? {
                let id = st["id"].as_u64().ok_or_else(bad)? as StateId;
                let mut props: Vec<(&str, &str)> = st["properties"]
                    .as_object()
                    .map(|o| o.iter().filter_map(|(k, v)| Some((k.as_str(), v.as_str()?))).collect())
                    .unwrap_or_default();
                s.by_key.insert(key(name, &mut props), id);
                if st["default"].as_bool() == Some(true) {
                    s.default.insert(name.clone(), id);
                }
                s.count = s.count.max(id as usize + 1);
            }
        }
        Ok(s)
    }
    /// Falls back to the block's default state if the properties do not match; None for unknown blocks.
    pub fn id(&self, name: &str, props: &mut [(&str, &str)]) -> Option<StateId> {
        self.by_key.get(&key(name, props)).or_else(|| self.default.get(name)).copied()
    }
    pub fn default_id(&self, name: &str) -> Option<StateId> {
        self.default.get(name).copied()
    }
}
