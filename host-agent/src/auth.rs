use subtle::ConstantTimeEq;

pub fn verify_token(expected: &str, provided: &str) -> bool {
    let a = expected.as_bytes();
    let b = provided.as_bytes();
    if a.len() != b.len() || a.is_empty() {
        return false;
    }
    bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::verify_token;

    #[test]
    fn test_constant_time_token() {
        assert!(verify_token("abcdef0123456789", "abcdef0123456789"));
        assert!(!verify_token("abcdef0123456789", "abcdef0123456780"));
        assert!(!verify_token("abcdef", "abc"));
        assert!(!verify_token("", ""));
    }
}
