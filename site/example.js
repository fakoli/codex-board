(() => {
  const messages = document.querySelectorAll("#messages li");
  const routes = document.querySelectorAll("#diagram g[data-route]");
  const controls = document.getElementById("controls");
  const steps = document.getElementById("steps");
  const previous = document.getElementById("previous");
  const next = document.getElementById("next");
  const position = document.getElementById("position");
  const stepButtons = [];
  let selected = 0;

  function select(index) {
    selected = (index + messages.length) % messages.length;
    messages.forEach((message, i) => {
      message.hidden = i !== selected;
    });
    routes.forEach((route, i) => {
      route.classList.toggle("active", i === selected);
    });
    stepButtons.forEach((button, i) => {
      button.setAttribute("aria-pressed", i === selected ? "true" : "false");
    });
    position.textContent = `${selected + 1} / ${messages.length}`;
  }

  for (let i = 0; i < messages.length; i += 1) {
    const button = document.createElement("button");
    button.type = "button";
    button.textContent = String(i + 1);
    button.setAttribute("aria-label", `Show step ${i + 1}`);
    button.addEventListener("click", () => select(i));
    stepButtons.push(button);
    steps.append(button);
  }

  previous.addEventListener("click", () => select(selected - 1));
  next.addEventListener("click", () => select(selected + 1));
  select(0);
  controls.hidden = false;
})();
