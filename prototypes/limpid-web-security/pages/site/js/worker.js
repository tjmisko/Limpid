self.onmessage = async () => { let r; try { r = await (await fetch("../data/data.json")).text(); } catch (e) { r = "fetch-error " + e.message; } postMessage(r); };
