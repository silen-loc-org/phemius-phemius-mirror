(() => {
  const status = document.getElementById("guest-login-status");
  const token = window.location.hash.slice(1);

  // Clear the bearer token from browser history before making the claim request.
  window.history.replaceState(null, document.title, "/auth/guest");

  if (!/^[a-f0-9]{32}$/i.test(token)) {
    status.textContent = "This guest pass is missing or invalid. Ask the admin for a new QR code.";
    return;
  }

  fetch("/auth/guest/claim", {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8" },
    body: new URLSearchParams({ token }),
  })
    .then((response) => {
      if (!response.ok) throw new Error("Guest pass unavailable");
      window.location.replace("/");
    })
    .catch(() => {
      status.textContent = "This guest pass has expired or can’t create an account. Ask the admin for a new QR code.";
    });
})();
