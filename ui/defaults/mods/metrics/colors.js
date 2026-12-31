// The colors of the series and of the cells of a grid, for a light and a dark ground.
const LIGHT = {
  series: ["#2f5fd0", "#1c8a56", "#7a4fb0", "#b06a14"],
  rest: "#a39e94",
  heat: [["#eae6d8", "#1a1a18"], ["#d3def6", "#1a1a18"], ["#a3b9ec", "#1a1a18"], ["#4a74d8", "#ffffff"], ["#1e3878", "#ffffff"]],
};
const DARK = {
  series: ["#5f86ee", "#3f9c78", "#a47be0", "#c07a28"],
  rest: "#6f6c65",
  heat: [["#262521", "#f5f2e8"], ["#26304a", "#f5f2e8"], ["#33477c", "#f5f2e8"], ["#4a69bd", "#ffffff"], ["#9db4ee", "#1a1a18"]],
};

function isDark(color) {
  const [red, green, blue] = [1, 3, 5].map(at => parseInt(color.slice(at, at + 2), 16));
  return 0.299 * red + 0.587 * green + 0.114 * blue < 128;
}

export const colorsOn = ground => isDark(ground) ? DARK : LIGHT;
export const colorOf = (colors, hue) => hue === "x" ? colors.rest : colors.series[hue % colors.series.length];
// The cell of `value` in a grid whose largest value is `top`: its step from 0 to 4.
export const heatOf = (value, top) => value > 0 && top > 0 ? Math.min(4, Math.ceil(4 * Math.sqrt(value / top))) : 0;
