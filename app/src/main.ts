import { api, errorText } from "./api";
import { mountApp } from "./app";

mountApp(document, api).catch((e) => {
  const box = document.getElementById("form-error");
  if (box) box.textContent = `ClipCutter could not start: ${errorText(e)}`;
});
