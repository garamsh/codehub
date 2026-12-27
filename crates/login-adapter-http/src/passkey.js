// Runs the passkey ceremonies of the login module's pages: a button with `data-passkey`
// `sign-in` or `register` asks the module for the options, has the browser create or get the
// credential, sends the response back and follows the address the module answers with, which a
// refusal names too where the person must sign in again first.
"use strict";

function bytes(text) {
  const base64 = text.replace(/-/g, "+").replace(/_/g, "/");
  return Uint8Array.from(atob(base64), (character) => character.charCodeAt(0));
}

function text(buffer) {
  let binary = "";
  for (const byte of new Uint8Array(buffer)) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/, "");
}

async function post(path, body) {
  const answer = await fetch(path, {
    method: "POST",
    credentials: "same-origin",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
  const read = await answer.json();
  if (!answer.ok) {
    if (read.redirect) {
      window.location.assign(read.redirect);
    }
    throw new Error(read.error || "the sign-in service refused the request");
  }
  return read;
}

async function signIn(button) {
  const options = (await post("/sign-in/passkey/options", {})).publicKey;
  options.challenge = bytes(options.challenge);
  const credential = await navigator.credentials.get({ publicKey: options });
  const response = credential.response;
  return post("/sign-in/passkey", {
    next: button.dataset.next || "",
    rawId: text(credential.rawId),
    clientDataJSON: text(response.clientDataJSON),
    authenticatorData: text(response.authenticatorData),
    signature: text(response.signature),
    userHandle: response.userHandle ? text(response.userHandle) : null,
  });
}

async function register(button) {
  const name = document.getElementById(button.dataset.nameField);
  const options = (await post("/account/passkeys/options", {})).publicKey;
  options.challenge = bytes(options.challenge);
  options.user.id = bytes(options.user.id);
  for (const excluded of options.excludeCredentials) {
    excluded.id = bytes(excluded.id);
  }
  const credential = await navigator.credentials.create({ publicKey: options });
  const response = credential.response;
  return post("/account/passkeys", {
    name: name ? name.value : "",
    clientDataJSON: text(response.clientDataJSON),
    attestationObject: text(response.attestationObject),
    transports: response.getTransports ? response.getTransports() : [],
  });
}

document.addEventListener("DOMContentLoaded", () => {
  for (const button of document.querySelectorAll("button[data-passkey]")) {
    const status = document.getElementById(button.dataset.status);
    button.addEventListener("click", async () => {
      button.disabled = true;
      try {
        const done = button.dataset.passkey === "register" ? await register(button) : await signIn(button);
        window.location.assign(done.redirect);
      } catch (error) {
        if (status) {
          status.textContent = error.message;
        }
        button.disabled = false;
      }
    });
  }
});
