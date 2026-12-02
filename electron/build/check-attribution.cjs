// Electron Builder beforePack hook. Packaging embeds the generated default
// profile (extraResources in package.json), so refuse to pack unless that
// collection exists and was generated from this checkout's locked inputs.
// The hook lives inside the Electron project because the packager may detect
// this directory as its workspace root (including on native Windows).
const checkAttribution = require('../../scripts/release/check-attribution.cjs');

module.exports = async function beforePack() {
  checkAttribution(checkAttribution.attributionDirectory());
};
module.exports.attributionDirectory = checkAttribution.attributionDirectory;
