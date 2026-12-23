//! Signed-in catalog favorites (`POST /v1/me/favorites?ids[songs]={id}`).

use crate::{API_BASE, AppleMusic, encode_segment};

impl AppleMusic {
    /// Adds a catalog song to the signed-in user's favorites.
    /// Apple documents no call to remove one.
    pub fn add_favorite_song(&self, catalog_id: &str) -> lyra_core::Result<()> {
        let url = favorite_song_url(catalog_id)?;
        self.require_user()?;
        self.post_api(&url, None)?;
        Ok(())
    }
}

fn favorite_song_url(catalog_id: &str) -> lyra_core::Result<String> {
    let id = catalog_id.trim();
    if id.is_empty() || lyra_core::is_library_song_id(id) {
        return Err(lyra_core::Error::NotFound);
    }
    Ok(format!(
        "{API_BASE}/v1/me/favorites?ids[songs]={}",
        encode_segment(id)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lyra_core::{Catalog, Credentials};

    #[test]
    fn favorite_song_request_matches_fixture() {
        let url = favorite_song_url("907242702").unwrap();
        assert_eq!(
            format!("POST {url}"),
            "POST https://amp-api.music.apple.com/v1/me/favorites?ids[songs]=907242702"
        );
        assert!(url.starts_with(&crate::absolute_api("/v1/me/favorites")));
        assert!(!url.contains("/v1/me/ratings"));
        assert!(!url.contains("Bearer") && !url.contains("Media-User-Token"));
    }

    #[test]
    fn favorite_song_request_encodes_the_id_and_rejects_empty() {
        let url = favorite_song_url("  1&ids[albums]=2  ").unwrap();
        assert_eq!(
            format!("POST {url}"),
            "POST https://amp-api.music.apple.com/v1/me/favorites?ids[songs]=1%26ids%5Balbums%5D%3D2"
        );
        assert_eq!(url.matches("ids[songs]=").count(), 1);
        assert!(favorite_song_url("").is_err());
        assert!(favorite_song_url("   ").is_err());
    }

    #[test]
    fn add_favorite_does_not_call_the_network_when_signed_out() {
        let signed_out = AppleMusic::new(Credentials::default());
        assert!(matches!(
            signed_out.add_favorite_song("907242702"),
            Err(lyra_core::Error::Unauthorized)
        ));

        let signed_in = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        assert!(matches!(
            signed_in.add_favorite_song("  "),
            Err(lyra_core::Error::NotFound)
        ));
    }

    #[test]
    fn catalog_lyrics_and_favorites_reject_an_upload_before_requests() {
        let client = AppleMusic::new(Credentials::default());
        assert!(matches!(
            client.lyrics("i.Uploaded"),
            Err(lyra_core::Error::NotFound)
        ));
        assert!(matches!(
            client.add_favorite_song("i.Uploaded"),
            Err(lyra_core::Error::NotFound)
        ));
        assert!(matches!(
            favorite_song_url(" i.Uploaded "),
            Err(lyra_core::Error::NotFound)
        ));
    }

    #[test]
    fn favorites_post_refuses_an_off_host_url() {
        let client = AppleMusic::new(Credentials {
            developer_token: "dev-token".into(),
            media_user_token: "user-token".into(),
            storefront: "us".into(),
        });
        let err = client
            .post_api(
                "https://evil.example/v1/me/favorites?ids[songs]=1&token=secret",
                None,
            )
            .unwrap_err();
        assert!(err.to_string().contains("refused"));
        assert!(!err.to_string().contains("secret"));
    }
}
