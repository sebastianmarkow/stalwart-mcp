//! Contacts over CardDAV, for one account.

use std::sync::Arc;

use crate::config::StalwartConfig;
use crate::dav::xml::{CARDDAV, DAV};
use crate::dav::{Dav, Query, Service, href_path};
use crate::error::ToolError;
use crate::upstream::{AuthLatch, Forbidden};

const CONTACTS: Service = Service {
    ns: CARDDAV,
    well_known: "/.well-known/carddav",
    home_set: "addressbook-home-set",
    data: "address-data",
    media_type: "text/vcard; charset=utf-8",
    ending: ".vcf",
    noun: "contact",
    // An app password made for calendars or mail has no permission for
    // contacts. That must not stop calendars and mail.
    forbidden: Forbidden::RejectsLoginIfExplained,
};

/// The contacts of an account. One is read and written as any DAV object
/// is (`Dav`).
pub(crate) struct CardDav {
    dav: Dav,
}

impl std::ops::Deref for CardDav {
    type Target = Dav;

    fn deref(&self) -> &Dav {
        &self.dav
    }
}

const PROPFIND_BOOKS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/></D:prop></D:propfind>"#;

impl CardDav {
    /// Discovers the account's contacts home (`Dav::connect`).
    pub(crate) async fn connect_with(
        cfg: &StalwartConfig,
        latch: Arc<AuthLatch>,
        slots: Arc<tokio::sync::Semaphore>,
    ) -> Result<CardDav, ToolError> {
        let dav = Dav::connect(&CONTACTS, cfg, latch, slots).await?;
        Ok(CardDav { dav })
    }

    /// The hrefs of the account's address books.
    pub(crate) async fn address_books(&self) -> Result<Vec<String>, ToolError> {
        let found = self.propfind(self.home(), "1", PROPFIND_BOOKS).await?;
        let is_book = |r: &&crate::dav::xml::DavResponse| {
            r.prop(DAV, "resourcetype")
                .is_some_and(|t| t.child(CARDDAV, "addressbook").is_some())
        };
        let books = found.iter().filter(is_book);
        Ok(books.map(|r| href_path(&r.href)).collect())
    }

    /// Every contact of an address book, with these properties of its
    /// vCard: a photo is not read to search for a name.
    pub(crate) async fn all(&self, book: &str, properties: &[&str]) -> Result<Query, ToolError> {
        let properties: String = properties
            .iter()
            .map(|name| format!(r#"<C:prop name="{name}"/>"#))
            .collect();
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><C:addressbook-query xmlns:D="DAV:" xmlns:C="{CARDDAV}"><D:prop><D:getetag/><C:address-data>{properties}</C:address-data></D:prop><C:filter/></C:addressbook-query>"#
        );
        self.report(book, &body).await
    }
}
