//! The desktop of a Linux guest, through AT-SPI in the account's session.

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
    Ok(serde_json::to_vec(&proto::desktop::Trusted {
        accessibility: true,
        screen: true,
        ..Default::default()
    })
    .expect("plain data"))
}
