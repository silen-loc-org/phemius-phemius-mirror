(() => {
  document.querySelectorAll(".genre-suggest").forEach((genreButton) => {
    const form = genreButton.closest("form");
    const genreInput = form.querySelector("#genre");
    const genreStatus = form.querySelector("#genre-status");
    genreButton.addEventListener("click", async () => {
      genreButton.disabled = true;
      genreButton.textContent = "Thinking…";
      genreStatus.classList.remove("chat-status-error");
      genreStatus.textContent = "Finding the best genre…";
      try {
        const response = await fetch(genreButton.dataset.endpoint, {
          method: "POST",
          headers: { "Content-Type": "application/json", Accept: "application/json" },
          body: JSON.stringify({
            title: form.querySelector("#title").value,
            artist: form.querySelector("#artist").value,
            album: form.querySelector("#album").value,
            year: form.querySelector("#year").value,
          }),
        });
        const result = await response.json();
        if (!response.ok) throw new Error(result.error || "The suggestion could not be completed.");
        genreInput.value = result.genre;
        genreStatus.textContent = result.genre
          ? `Suggested “${result.genre}”.`
          : "No suitable genre found.";
      } catch (error) {
        genreStatus.textContent = error instanceof Error ? error.message : "The suggestion could not be completed.";
        genreStatus.classList.add("chat-status-error");
      } finally {
        genreButton.disabled = false;
        genreButton.textContent = "Auto-fill";
      }
    });
  });

  const form = document.querySelector("#chat-form");
  if (!form) return;

  const transcript = document.querySelector("#chat-messages");
  const input = document.querySelector("#chat-input");
  const sendButton = document.querySelector("#chat-send");
  const status = document.querySelector("#chat-status");
  let messages = [];
  let conversationId = null;

  function addMessage(role, content) {
    transcript.querySelector(".chat-welcome")?.remove();
    const message = document.createElement("article");
    message.className = `chat-message chat-message-${role}`;
    message.setAttribute("aria-label", role === "assistant" ? "Assistant" : "You");

    const label = document.createElement("span");
    label.className = "chat-message-label";
    label.textContent = role === "assistant" ? "Phemius" : "You";
    const text = document.createElement("p");
    text.textContent = content;
    message.append(label, text);
    transcript.append(message);
    transcript.scrollTop = transcript.scrollHeight;
    return { message, text };
  }

  function setBusy(busy) {
    input.disabled = busy;
    sendButton.disabled = busy;
  }

  async function readSse(response, onEvent) {
    const reader = response.body.getReader();
    const decoder = new TextDecoder();
    let buffer = "";
    while (true) {
      const { value, done } = await reader.read();
      buffer = (buffer + decoder.decode(value || new Uint8Array(), { stream: !done })).replace(/\r\n?/g, "\n");
      let boundary;
      while ((boundary = buffer.indexOf("\n\n")) !== -1) {
        onEvent(buffer.slice(0, boundary));
        buffer = buffer.slice(boundary + 2);
      }
      if (done) break;
    }
    if (buffer.trim()) onEvent(buffer);
  }

  form.addEventListener("submit", async (event) => {
    event.preventDefault();
    const content = input.value.trim();
    if (!content || sendButton.disabled) return;

    const turn = { role: "user", content };
    const conversation = [...messages, turn];
    addMessage("user", content);
    const assistant = addMessage("assistant", "");
    status.classList.remove("chat-status-error");
    input.value = "";
    setBusy(true);
    status.textContent = "Thinking…";
    let completed = false;

    try {
      const response = await fetch(form.dataset.endpoint, {
        method: "POST",
        headers: { "Content-Type": "application/json", Accept: "text/event-stream" },
        body: JSON.stringify({ messages: conversation, conversation_id: conversationId }),
      });
      if (!response.ok) {
        const result = await response.json();
        throw new Error(result.error || "The request could not be completed.");
      }
      if (!response.body) throw new Error("Streaming is not supported by this browser.");

      await readSse(response, (frame) => {
        const event = frame.match(/^event:\s*(.+)$/m)?.[1] || "message";
        const data = frame.split("\n").filter((line) => line.startsWith("data:"))
          .map((line) => line.slice(5).replace(/^ /, "")).join("\n");
        if (!data) return;
        const payload = JSON.parse(data);
        if (event === "token") {
          assistant.text.textContent += payload.text;
          transcript.scrollTop = transcript.scrollHeight;
        } else if (event === "done") {
          conversationId = payload.conversation_id;
          messages = [...conversation, { role: "assistant", content: assistant.text.textContent }];
          completed = true;
        } else if (event === "error") {
          throw new Error(payload.error || "The reply could not be completed.");
        }
      });
      if (!completed) throw new Error("The reply ended before it was saved. Please try again.");
      status.textContent = "Powered by OpenCode Inference · Enter to send, Shift+Enter for a new line";
    } catch (error) {
      assistant.message.remove();
      transcript.querySelectorAll(".chat-message-user").item(transcript.querySelectorAll(".chat-message-user").length - 1)?.remove();
      input.value = content;
      status.textContent = error instanceof Error ? error.message : "Something went wrong. Please try again.";
      status.classList.add("chat-status-error");
    } finally {
      setBusy(false);
      input.focus();
    }
  });

  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      form.requestSubmit();
    }
  });
})();
