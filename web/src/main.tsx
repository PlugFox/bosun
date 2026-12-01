import { render } from "solid-js/web";
import "./style.css";

function BoardShell() {
  return (
    <main>
      <h1>Bosun board</h1>
    </main>
  );
}

render(() => <BoardShell />, document.getElementById("app")!);
