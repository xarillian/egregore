//! The names the operator and the aeon go by on the board.

/// The board name the operator falls back to when the login cannot be read.
const FALLBACK_OPERATOR: &str = "operator";

/// Returns the operator's board name, the login that runs egregore (`$USER`), or `operator` when it is unset.
#[must_use]
pub fn operator_name() -> String {
    operator_name_with(|name| std::env::var(name).ok())
}

/// Returns the operator's board name using `lookup` for environment variable queries.
#[must_use]
pub fn operator_name_with(lookup: impl Fn(&str) -> Option<String>) -> String {
    lookup("USER").filter(|user| !user.trim().is_empty()).unwrap_or_else(|| FALLBACK_OPERATOR.to_owned())
}

#[cfg(test)]
mod tests {
    use super::operator_name_with;

    #[test]
    fn the_operator_goes_by_their_login_or_else_operator() {
        // Setup
        let logged_in = |name: &str| (name == "USER").then(|| "xarillian".to_owned());
        let unset = |_: &str| None;
        let blank = |_: &str| Some(" ".to_owned());

        // Execute
        let names = [operator_name_with(logged_in), operator_name_with(unset), operator_name_with(blank)];

        // Assert
        assert_eq!(names, ["xarillian", "operator", "operator"]);
    }
}
