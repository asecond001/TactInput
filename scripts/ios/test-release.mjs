import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import {checkCandidateForAction, verifySigningReportMatch} from './testflight-handoff.mjs';
import {selectMatchingBuild, assertBuildValidForDelivery} from './testflight-owner.mjs';

const candidate = JSON.parse(fs.readFileSync('ci/testflight-candidate.json', 'utf8'));
test('release actions reject unpinned or mismatched source', () => {
  const commit = 'a'.repeat(40);
  assert.throws(() => checkCandidateForAction({candidate, action:'upload', headCommit:commit}));
  assert.throws(() => checkCandidateForAction({candidate, action:'upload', headCommit:'b'.repeat(40), queuedCommit:commit}));
  assert.equal(checkCandidateForAction({candidate, action:'upload', headCommit:commit, queuedCommit:commit}).sourceCommitChecked, true);
});
test('IPA handoff requires both bundles and matching content hash', () => {
  const report = {verified:true, teamId:candidate.teamId, certificateSha256:candidate.certificateSha256,
    marketingVersion:candidate.marketingVersion, buildNumber:candidate.buildNumber, appGroupId:candidate.appGroupId,
    bundles:{app:{bundleId:candidate.bundleBaseId,xcarchiveVerified:true,ipaVerified:true},
      keyboard:{bundleId:candidate.keyboardBundleId,xcarchiveVerified:true,ipaVerified:true}}, ipa:{sha256:'c'.repeat(64)}};
  assert.equal(verifySigningReportMatch({signingReport:report,candidate,actualIpaSha256:'c'.repeat(64)}).verified,true);
  assert.throws(() => verifySigningReportMatch({signingReport:report,candidate,actualIpaSha256:'d'.repeat(64)}));
  report.bundles.keyboard.ipaVerified=false;
  assert.throws(() => verifySigningReportMatch({signingReport:report,candidate,actualIpaSha256:'c'.repeat(64)}));
});
test('TestFlight delivery matches marketing version and rejects processing builds', () => {
  const builds=[{id:'build',attributes:{version:'1',processingState:'PROCESSING'},relationships:{preReleaseVersion:{data:{id:'version'}}}}];
  const included=[{id:'version',type:'preReleaseVersions',attributes:{version:'0.2.1'}}];
  const build=selectMatchingBuild({builds,included,marketingVersion:'0.2.1',buildNumber:'1'});
  assert.throws(()=>assertBuildValidForDelivery(build));
  assert.throws(()=>selectMatchingBuild({builds,included,marketingVersion:'0.3.0',buildNumber:'1'}));
});
