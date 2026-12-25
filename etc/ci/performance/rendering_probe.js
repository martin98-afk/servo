// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

(() => {
    const body = document.body;
    body.style.margin = "0";
    body.innerHTML = '<div id="rows"></div><div style="width:10px"></div><svg width="2" height="2"></svg>';
    const rows = body.firstElementChild;
    const target = rows.nextElementSibling;
    rows.innerHTML = "<section><span>row</span></section>".repeat(2000);
    const checks = {};
    let sum = 0;
    function reflow(i) {
        target.style.width = (10 + i % 2) + "px";
        sum += target.offsetWidth;
    }
    function mutate(i) {
        rows.setAttribute("data-state", String(i));
    }
    function measure(fn, count) {
        for (let i = 0; i < 6; i++) fn(i);
        const start = performance.now();
        for (let i = 0; i < count; i++) fn(i);
        return performance.now() - start;
    }
    const timings = {
        layout_ms: measure(reflow, 60),
        attributes_ms: measure(mutate, 100),
    };
    checks.width_sum = sum;
    checks.last_attribute = rows.getAttribute("data-state");
    body.innerHTML = `<div style="position:relative;width:240px;height:120px">
        <div style="width:72px;height:30px"></div>
        <div style="position:absolute;left:anchor(--pin right, 2px);top:anchor(--pin bottom, 3px)"></div>
        <div style="position:absolute;position-anchor:--pin;left:anchor(right, 2px);top:anchor(bottom, 3px)"></div>
    </div>`;
    const [pin, explicit, implicit] = body.firstElementChild.children;
    const pos = el => [el.offsetLeft, el.offsetTop];
    checks.before = pos(explicit);
    pin.style.setProperty("anchor-name", "--pin");
    checks.named = pos(explicit);
    checks.implicit = pos(implicit);
    pin.style.width = "96px";
    checks.resize = pos(explicit);
    pin.remove();
    checks.removed = pos(explicit);
    body.innerHTML = '<div style="container-type:inline-size;width:300px"><div style="width:10cqw"></div></div>';
    const container = body.firstElementChild;
    checks.cqw = [container.firstChild.offsetWidth];
    container.style.width = "400px";
    checks.cqw.push(container.firstChild.offsetWidth);
    const ctx = document.createElement("canvas").getContext("2d");
    ctx.translate(50, 0);
    ctx.fillRect(-50, 0, 100, 50);
    ctx.clearRect(-50, 0, 50, 50);
    const alpha = x => ctx.getImageData(x, 25, 1, 1).data[3];
    checks.canvas = [alpha(25), alpha(75)];
    ctx.resetTransform();
    ctx.clearRect(50, 0, 50, 50);
    checks.canvas.push(alpha(75));
    return JSON.stringify({checks, timings});
})()
