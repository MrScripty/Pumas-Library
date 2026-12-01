// No-inference desktop packaging configuration.
//
// Reuses the base electron-builder configuration from package.json and swaps
// in the distinct application identity and installer names for the
// GUI-without-inference line, which embeds the --no-default-features backend
// staged in resources/bin. Invoked as:
//   electron-builder --linux|--mac|--win --publish never -c ./electron-builder.no-inference.cjs
// (a config file path: electron-builder has no `-c.key=value` CLI overrides,
// so flags like `-c.appId=...` are misread as a config filename).
const base = require('./package.json').build;

module.exports = {
  ...base,
  appId: 'com.pumas.library.no-inference',
  extraResources: base.extraResources.map(resource => resource.from === 'resources/bin'
    ? { ...resource, filter: ['pumas-rpc', 'pumas-rpc.exe'] }
    : resource),
  appImage: {
    ...base.appImage,
    artifactName: 'PumasLibrary_${version}_Portable_Linux_x86_64_NoInference.${ext}',
  },
  deb: {
    ...base.deb,
    artifactName: 'PumasLibrary_${version}_Setup_Linux_x86_64_NoInference.${ext}',
  },
  nsis: {
    ...base.nsis,
    artifactName: 'PumasLibrary_${version}_Setup_Windows_x86_64_NoInference.${ext}',
  },
  portable: {
    ...base.portable,
    artifactName: 'PumasLibrary_${version}_Portable_Windows_x86_64_NoInference.${ext}',
  },
  dmg: {
    ...base.dmg,
    artifactName: 'PumasLibrary_${version}_Setup_MacOS_arm64_NoInference.${ext}',
  },
};
