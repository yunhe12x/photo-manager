"use strict";
const input = document.querySelector("#directory");
const message = document.querySelector("#message");
document.querySelector("#quit").addEventListener("click",async () => {
  await fetch("api/quit",{method:"POST"});
  document.body.replaceChildren(document.createTextNode("Photo Manager 已退出，可以关闭此页面。"));
});
fetch("api/open").then(r => r.json()).then(last => {
  if (!input.value && typeof last === "string") input.value = last;
  if (input.value && location.search === "?open") document.querySelector("form").requestSubmit();
}).catch(() => { message.textContent = "请重新启动 Photo Manager。"; });

document.querySelector("form").addEventListener("submit", async event => {
  event.preventDefault();
  const buttons = document.querySelectorAll("button");
  for (const button of buttons) button.disabled = true;
  message.classList.remove("error");
  message.textContent = "正在打开图库… 首次扫描网络共享可能需要较长时间，请保持应用运行。";
  const timer = setInterval(async () => {
    try {
      const progress = await (await fetch("api/progress")).json();
      if (progress && buttons[0].disabled) message.textContent = progress;
    } catch { /* The open request will display any error. */ }
  }, 1200);
  try {
    const response = await fetch("api/open", {
      method: "POST", headers: {"Content-Type":"application/json"},
      body: JSON.stringify({directory: input.value.trim(), refresh: event.submitter?.id === "refresh"}),
    });
    if (!response.ok) throw new Error((await response.json()).error);
    location.replace("./");
  } catch (error) {
    message.classList.add("error");
    message.textContent = "打开失败，请检查路径、共享连接和读写权限。 " + error.message;
    for (const button of buttons) button.disabled = false;
  } finally {
    clearInterval(timer);
  }
});
