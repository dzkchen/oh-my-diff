use super::*;

fn hold(lid_closed: bool) -> Value {
    json!({"reason": "agents working", "lid_closed": lid_closed, "max_duration_ms": 60_000})
}

#[test]
fn leases_belong_to_their_owner_and_current_source() {
    let leases = Leases::default();
    let held = leases.hold("a", "s1", &hold(true)).unwrap();
    assert_eq!(held["lid_closed"], false);
    assert_eq!(
        leases
            .release("b", &json!({"lease": held["lease"]}))
            .unwrap(),
        json!({"released": false})
    );
    let mut renew = hold(false);
    renew["lease"] = held["lease"].clone();
    assert_eq!(leases.hold("a", "s1", &renew).unwrap(), held);
    assert_ne!(leases.hold("b", "s1", &renew).unwrap(), held);
    for _ in 1..LEASES_PER_OWNER {
        leases.hold("a", "s1", &hold(false)).unwrap();
    }
    assert_eq!(
        leases.hold("a", "s1", &hold(false)).unwrap_err(),
        "power_lease_limit"
    );
    assert_eq!(
        leases
            .hold("b", "s1", &json!({"reason": "x", "max_duration_ms": 1000}))
            .unwrap_err(),
        "power_request_invalid"
    );
    leases.retain(&BTreeMap::from([("a".to_owned(), "s2".to_owned())]));
    assert_eq!(
        leases
            .release("a", &json!({"lease": held["lease"]}))
            .unwrap(),
        json!({"released": false})
    );
    leases.hold("a", "s2", &hold(false)).unwrap();
}
