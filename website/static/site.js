const chat = document.querySelector(".chat");
const switches = document.querySelectorAll(".switches input");
const search = document.querySelector("#search");
const count = document.querySelector("#count");
const groups = [...document.querySelectorAll(".group")];

function applySwitch(input) {
  chat.querySelector(`[data-plugin="${input.value}"]`).classList.toggle("active", input.checked);
}

function filterPlugins() {
  const wanted = search.value.trim().toLowerCase();
  let shown = 0;

  for (const group of groups) {
    const entries = [...group.querySelectorAll("dl div")];

    for (const entry of entries) {
      entry.hidden = !entry.textContent.toLowerCase().includes(wanted);
    }

    const visible = entries.filter((entry) => !entry.hidden).length;
    group.hidden = visible === 0;
    shown += visible;
  }

  count.textContent = shown === 0 ? "No plugin matches. Try a shorter word." : `${shown} plugins`;
}

switches.forEach((input) => {
  applySwitch(input);
  input.addEventListener("change", () => applySwitch(input));
});

search.addEventListener("input", filterPlugins);
filterPlugins();
