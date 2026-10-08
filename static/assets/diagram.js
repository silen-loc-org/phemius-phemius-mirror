(() => {
  const states = new WeakMap();
  let activeDrag = null;

  function readViewBox(svg) {
    const values = svg
      .getAttribute("viewBox")
      ?.trim()
      .split(/[\s,]+/)
      .map(Number);
    if (
      values?.length === 4 &&
      values.every(Number.isFinite) &&
      values[2] > 0 &&
      values[3] > 0
    ) {
      return { x: values[0], y: values[1], width: values[2], height: values[3] };
    }

    const bounds = svg.getBBox();
    if (bounds.width <= 0 || bounds.height <= 0) return null;
    const viewBox = {
      x: bounds.x,
      y: bounds.y,
      width: bounds.width,
      height: bounds.height,
    };
    svg.setAttribute(
      "viewBox",
      `${viewBox.x} ${viewBox.y} ${viewBox.width} ${viewBox.height}`,
    );
    return viewBox;
  }

  function stateFor(viewport) {
    const svg = viewport.querySelector("svg");
    if (!svg) return null;
    const existing = states.get(svg);
    if (existing) return existing;

    const original = readViewBox(svg);
    if (!original) return null;
    const state = {
      svg,
      viewport,
      original,
      current: { ...original },
      drag: null,
    };
    states.set(svg, state);
    return state;
  }

  function applyViewBox(state, viewBox) {
    const width = Math.max(state.original.width / 8, Math.min(state.original.width, viewBox.width));
    const height = width * (state.original.height / state.original.width);
    const maxX = state.original.x + state.original.width - width;
    const maxY = state.original.y + state.original.height - height;
    const x = Math.max(state.original.x, Math.min(maxX, viewBox.x));
    const y = Math.max(state.original.y, Math.min(maxY, viewBox.y));

    state.current = { x, y, width, height };
    state.svg.setAttribute("viewBox", `${x} ${y} ${width} ${height}`);
  }

  function zoom(state, factor, clientX, clientY) {
    const current = state.current;
    let anchor = {
      x: current.x + current.width / 2,
      y: current.y + current.height / 2,
    };

    if (Number.isFinite(clientX) && Number.isFinite(clientY)) {
      try {
        const screen = new DOMPoint(clientX, clientY);
        const diagramPoint = screen.matrixTransform(state.svg.getScreenCTM().inverse());
        anchor = { x: diagramPoint.x, y: diagramPoint.y };
      } catch {
        // Zoom toward the diagram center when screen-coordinate conversion fails.
      }
    }

    const width = Math.max(
      state.original.width / 8,
      Math.min(state.original.width, current.width * factor),
    );
    const scale = width / current.width;
    const height = width * (state.original.height / state.original.width);
    applyViewBox(state, {
      x: anchor.x - (anchor.x - current.x) * scale,
      y: anchor.y - (anchor.y - current.y) * scale,
      width,
      height,
    });
  }

  function pan(state, dx, dy) {
    if (!state.viewport.clientWidth || !state.viewport.clientHeight) return;
    applyViewBox(state, {
      ...state.current,
      x: state.current.x - (dx * state.current.width) / state.viewport.clientWidth,
      y: state.current.y - (dy * state.current.height) / state.viewport.clientHeight,
    });
  }

  document.addEventListener("click", (event) => {
    if (!(event.target instanceof Element)) return;
    const button = event.target.closest("[data-diagram-action]");
    if (!button) return;
    const viewport = button.closest(".mermaid-diagram")?.querySelector("[data-mermaid-viewport]");
    if (!viewport) return;
    const state = stateFor(viewport);
    if (!state) return;

    switch (button.dataset.diagramAction) {
      case "zoom-in":
        zoom(state, 0.8);
        break;
      case "zoom-out":
        zoom(state, 1.25);
        break;
      case "reset":
        applyViewBox(state, state.original);
        break;
    }
  });

  document.addEventListener(
    "wheel",
    (event) => {
      if (!(event.target instanceof Element)) return;
      const viewport = event.target.closest("[data-mermaid-viewport]");
      if (!viewport) return;
      const state = stateFor(viewport);
      if (!state) return;
      event.preventDefault();
      zoom(state, Math.exp(event.deltaY * 0.001), event.clientX, event.clientY);
    },
    { passive: false },
  );

  document.addEventListener("pointerdown", (event) => {
    if (event.button !== 0 || !(event.target instanceof Element)) return;
    const viewport = event.target.closest("[data-mermaid-viewport]");
    if (!viewport) return;
    const state = stateFor(viewport);
    if (!state) return;

    activeDrag = {
      state,
      pointerId: event.pointerId,
      x: event.clientX,
      y: event.clientY,
    };
    viewport.classList.add("is-dragging");
    viewport.setPointerCapture?.(event.pointerId);
    event.preventDefault();
  });

  document.addEventListener("pointermove", (event) => {
    if (!activeDrag || activeDrag.pointerId !== event.pointerId) return;
    const dx = event.clientX - activeDrag.x;
    const dy = event.clientY - activeDrag.y;
    activeDrag.x = event.clientX;
    activeDrag.y = event.clientY;
    pan(activeDrag.state, dx, dy);
    event.preventDefault();
  });

  function stopDragging(event) {
    if (!activeDrag || activeDrag.pointerId !== event.pointerId) return;
    activeDrag.state.viewport.classList.remove("is-dragging");
    activeDrag = null;
  }

  document.addEventListener("pointerup", stopDragging);
  document.addEventListener("pointercancel", stopDragging);

  document.addEventListener("keydown", (event) => {
    if (!(event.target instanceof Element)) return;
    const viewport = event.target.closest("[data-mermaid-viewport]");
    if (!viewport) return;
    const state = stateFor(viewport);
    if (!state) return;

    switch (event.key) {
      case "+":
      case "=":
        zoom(state, 0.8);
        event.preventDefault();
        break;
      case "-":
        zoom(state, 1.25);
        event.preventDefault();
        break;
      case "0":
        applyViewBox(state, state.original);
        event.preventDefault();
        break;
      case "ArrowLeft":
        pan(state, state.viewport.clientWidth * 0.1, 0);
        event.preventDefault();
        break;
      case "ArrowRight":
        pan(state, -state.viewport.clientWidth * 0.1, 0);
        event.preventDefault();
        break;
      case "ArrowUp":
        pan(state, 0, state.viewport.clientHeight * 0.1);
        event.preventDefault();
        break;
      case "ArrowDown":
        pan(state, 0, -state.viewport.clientHeight * 0.1);
        event.preventDefault();
        break;
    }
  });
})();
