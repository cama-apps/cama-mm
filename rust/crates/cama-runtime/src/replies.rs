//! Replies whose outcome is the caller's own result.
//!
//! Each function converts a failed Discord response into the caller's error
//! type, so a handler can end with the reply it sends.

use std::sync::Arc;

use crate::registration::{InteractionResponder, InteractionResponse, InteractionResponseError};

/// Send the initial response.
pub async fn respond<E: From<InteractionResponseError>>(
    responder: &Arc<dyn InteractionResponder>,
    response: InteractionResponse,
) -> Result<(), E> {
    Ok(responder.respond(response).await?)
}

/// Send another message after the initial response.
pub async fn followup<E: From<InteractionResponseError>>(
    responder: &Arc<dyn InteractionResponder>,
    response: InteractionResponse,
) -> Result<(), E> {
    Ok(responder.followup(response).await?)
}

/// Respond with text only the invoking user sees.
pub async fn respond_ephemeral<E: From<InteractionResponseError>>(
    responder: &Arc<dyn InteractionResponder>,
    content: impl Into<String>,
) -> Result<(), E> {
    respond(responder, private_message(content)).await
}

/// Follow up with text only the invoking user sees.
pub async fn followup_ephemeral<E: From<InteractionResponseError>>(
    responder: &Arc<dyn InteractionResponder>,
    content: impl Into<String>,
) -> Result<(), E> {
    followup(responder, private_message(content)).await
}

fn private_message(content: impl Into<String>) -> InteractionResponse {
    InteractionResponse::message(content)
        .ephemeral()
        .without_mentions()
}
