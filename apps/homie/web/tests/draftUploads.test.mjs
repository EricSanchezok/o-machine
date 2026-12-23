// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  CHAT_DRAFT, addDraftUploads, evaluateStagedAttachments, newDraftPaths,
  removeUploads, replaceUploads, resolveStagedUploads,
} from '../src/bridge/draftUploads.ts';

const empty = { blobUploads: {}, draftUploadIds: {} };
const first = { uploadId:'upl_1', localPath:'/a.txt', stage:'ready' };
const second = { uploadId:'upl_2', localPath:'/b.txt', stage:'uploading' };
const bot = 'test::bot';

test('a complete upload snapshot prunes all missing IDs and keeps failed attachments removable', () => {
  const chat = addDraftUploads(empty, CHAT_DRAFT, [first,second]);
  const drafts = addDraftUploads(chat, bot,[{...first,uploadId:'upl_3'}]);
  const failed = {...second,stage:'failed'};
  const next = replaceUploads(drafts,[failed]);
  assert.deepEqual(next.draftUploadIds, {chat:['upl_2']});
  const items = resolveStagedUploads(next.draftUploadIds.chat,next.blobUploads);
  assert.equal(evaluateStagedAttachments(items,1).hasFailed,true);
  assert.equal(evaluateStagedAttachments(items,1).hasPending,false);
  assert.deepEqual(removeUploads(next,['upl_2']),empty);
});

test('a late stage result cannot rewind a newer upload event', () => {
  const failed = {...first,stage:'failed'};
  const next = addDraftUploads(replaceUploads(empty, [failed]), CHAT_DRAFT,[first,first]);
  assert.equal(next.blobUploads[first.uploadId],failed);
  assert.deepEqual(next.draftUploadIds.chat,['upl_1']);
  assert.equal(evaluateStagedAttachments([failed]).allReady,false);
});

test('sending an earlier selection preserves later files and independent Bot selections', () => {
  const chat = addDraftUploads(empty, CHAT_DRAFT,[first]);
  assert.deepEqual(newDraftPaths(chat,CHAT_DRAFT,['/a.txt',' /b.txt ', '/b.txt','']),['/b.txt']);
  assert.deepEqual(newDraftPaths(chat,bot,['/a.txt']),['/a.txt']);
  const withBot = addDraftUploads(chat,bot,[{...first,uploadId:'upl_3'}]);
  const next = removeUploads(addDraftUploads(withBot,CHAT_DRAFT,[second]),[first.uploadId]);
  assert.deepEqual(next.draftUploadIds,{chat:['upl_2'],[bot]:['upl_3']});
  assert.equal(evaluateStagedAttachments([],1).allReady,false);
  assert.equal(evaluateStagedAttachments([],0).allReady,true);
});
