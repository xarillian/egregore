//! Declares the fieldless enums that the store persists, and the wire carries, by name.

/// Declares an enum whose variants each persist as one name, with `as_str` and `parse` built from that one list.
/// `$what` names the enum in `parse`'s error, as in "unknown author role `x`".
macro_rules! persisted_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident: $what:literal {
            $($(#[$variant_meta:meta])* $variant:ident = $persisted:literal,)+
        }
    ) => {
        $(#[$meta])*
        $vis enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            /// Returns the name this value persists as.
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $persisted,)+
                }
            }

            /// Parses a persisted name.
            ///
            /// # Errors
            ///
            /// Returns `Error::Validation` if `raw` names no value.
            pub fn parse(raw: &str) -> $crate::Result<Self> {
                match raw {
                    $($persisted => Ok(Self::$variant),)+
                    other => Err($crate::Error::Validation(format!(concat!("unknown ", $what, " `{}`"), other))),
                }
            }
        }
    };
}

pub(crate) use persisted_enum;
