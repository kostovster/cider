const ROLE_ADMIN: &str = "admin";
const ROLE_USER: &str = "user";

/// An account's role; only an admin reaches the operator surface.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Admin,
    User,
}

impl Role {
    const ALL: [Self; 2] = [Self::Admin, Self::User];

    /// The string stored in `users.role` and served on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => ROLE_ADMIN,
            Self::User => ROLE_USER,
        }
    }

    /// The role `value` names exactly, or [`None`] for any other string.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|role| role.as_str() == value)
    }
}

#[cfg(feature = "serde")]
impl serde::Serialize for Role {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Role {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = String::deserialize(deserializer)?;
        Self::parse(&value)
            .ok_or_else(|| serde::de::Error::unknown_variant(&value, &[ROLE_ADMIN, ROLE_USER]))
    }
}

#[cfg(test)]
mod test {
    use super::Role;

    #[test]
    fn each_role_parses_back_from_its_string() {
        assert_eq!(
            vec![("admin", Some(Role::Admin)), ("user", Some(Role::User))],
            [Role::Admin, Role::User]
                .into_iter()
                .map(|role| (role.as_str(), Role::parse(role.as_str())))
                .collect::<Vec<_>>(),
            "each role parses back from the string it stores",
        );
    }

    #[test]
    fn a_string_naming_no_role_exactly_parses_to_none() {
        assert_eq!(
            vec![None, None, None],
            ["Admin", "superuser", ""]
                .into_iter()
                .map(Role::parse)
                .collect::<Vec<_>>(),
            "only the exact stored strings name a role",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_writes_and_reads_the_stored_strings() {
        let written = (
            serde_json::to_string(&Role::Admin).ok(),
            serde_json::to_string(&Role::User).ok(),
        );
        let read = (
            serde_json::from_str::<Role>("\"admin\"").ok(),
            serde_json::from_str::<Role>("\"user\"").ok(),
        );
        assert_eq!(
            (
                (Some("\"admin\"".to_owned()), Some("\"user\"".to_owned())),
                (Some(Role::Admin), Some(Role::User))
            ),
            (written, read),
            "serde writes and reads the stored strings",
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn serde_refuses_a_string_naming_no_role() {
        assert!(
            serde_json::from_str::<Role>("\"superuser\"").is_err(),
            "only the stored strings read as a role",
        );
    }
}
