use super::{password_hash, verify_password};

#[test]
fn passwords_are_hashed_and_verified() {
    let hash = password_hash("correct horse battery staple").expect("hash password");
    assert!(verify_password("correct horse battery staple", &hash));
    assert!(!verify_password("wrong password", &hash));
}

#[test]
fn hashes_are_salted_so_they_differ_per_call() {
    let first = password_hash("same password").expect("hash once");
    let second = password_hash("same password").expect("hash twice");
    assert_ne!(first, second);
    assert!(verify_password("same password", &first));
    assert!(verify_password("same password", &second));
}
