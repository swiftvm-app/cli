//! The desktop of a macOS guest, through the accessibility of the login session.

use proto::Error;
use proto::agent::{Act, Elements, Trust};
use proto::desktop::Tree;

pub fn elements(_request: &Elements) -> Result<Tree, Error> {
    Err(super::unsupported("Reading the desktop"))
}

pub fn act(_request: &Act) -> Result<(), Error> {
    Err(super::unsupported("Working the desktop"))
}

pub fn trust(_request: &Trust) -> Result<Vec<u8>, Error> {
    Err(super::unsupported("Asking for permission"))
}
