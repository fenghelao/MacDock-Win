// with multiple adapters (integrated + dedicated) show the busiest one
const used = gpus.reduce((max, gpu) => Math.max(max, gpu.usage), 0);

return `GPU ${used.toFixed(0)}%`;
