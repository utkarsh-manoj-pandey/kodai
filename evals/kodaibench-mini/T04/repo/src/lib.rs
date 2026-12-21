use std::collections::HashMap;

pub fn merge_maps(base: &mut HashMap<String, i32>, extra: &HashMap<String, i32>) {
    let existing = base.get("total");
    for (k, v) in extra {
        base.insert(k.clone(), *v);
    }
    if let Some(prev) = existing {
        base.insert("prev_total".to_string(), *prev);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_records_prev_total() {
        let mut base = HashMap::from([("total".to_string(), 10)]);
        let extra = HashMap::from([("bonus".to_string(), 5)]);
        merge_maps(&mut base, &extra);
        assert_eq!(base.get("bonus"), Some(&5));
        assert_eq!(base.get("prev_total"), Some(&10));
    }
}
