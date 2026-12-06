//! The signed token the server hands out, and checking it.

use super::*;

/// Which product a license is for. The server keeps a key's places for each product apart (Xciter DSP has its own four), and signs a
/// different token for each.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Product {
    /// The Xciter Music Player (what every license in this client meant before Xciter DSP).
    #[default]
    Player,
    /// Xciter DSP, the system-wide sound processor.
    Dsp,
}

impl Product {
    /// The name the license server knows it by.
    pub fn as_str(self) -> &'static str {
        match self {
            Product::Player => "player",
            Product::Dsp => "dsp",
        }
    }
}

/// What the server signs for the Player: `{v:1, k, d, iat, exp, pro:true}`. A token for Xciter DSP says `dsp:true` and has no `pro`:
/// it reads as `pro: false` here, so it never unlocks the Player.
#[derive(Deserialize, Debug, Clone, PartialEq)]
pub struct Claims {
    /// Token format version; only 1 is accepted.
    pub v: u32,
    /// The license key.
    pub k: String,
    /// The device id the token was issued to.
    pub d: String,
    /// Issued at, in seconds since 1970.
    pub iat: u64,
    /// Expires at, in seconds since 1970.
    pub exp: u64,
    /// Whether the token grants Pro (the Player). Missing means false.
    #[serde(default)]
    pub pro: bool,
    /// Whether the token grants Xciter DSP. Missing means false.
    #[serde(default)]
    pub dsp: bool,
}

/// `base64url(payload).base64url(signature)`: the claims when the signature checks against `public_key`, the token
/// is for this device and has not run out, and says Pro; anything else is `None`.
pub fn verify_token(
    token: &str,
    public_key: &[u8; 32],
    device_id: &str,
    now: u64,
) -> Option<Claims> {
    verify_token_for(Product::Player, token, public_key, device_id, now)
}

/// Like `verify_token`, for the given product: the Player needs `pro`, Xciter DSP needs `dsp` and refuses a token that also says `pro`
/// (the server never makes one, so it is not from the server's rules). A token for one product is nothing to the other.
pub fn verify_token_for(
    product: Product,
    token: &str,
    public_key: &[u8; 32],
    device_id: &str,
    now: u64,
) -> Option<Claims> {
    let mut parts = token.split('.');
    let (body, signature) = (parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let key = VerifyingKey::from_bytes(public_key).ok()?;
    let signature = Signature::from_slice(&URL_SAFE_NO_PAD.decode(signature).ok()?).ok()?;
    key.verify(body.as_bytes(), &signature).ok()?;
    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(body).ok()?).ok()?;
    let for_product = match product {
        Product::Player => claims.pro,
        Product::Dsp => claims.dsp && !claims.pro,
    };
    if claims.v != 1 || claims.d != device_id || claims.exp <= now || !for_product {
        return None;
    }
    Some(claims)
}

/// The one rule for sharing: free computers are never found or asked; with Pro (or when the owner flips the constant) they are.
pub fn network_allowed(needs_pro: bool, pro: bool) -> bool {
    !needs_pro || pro
}
