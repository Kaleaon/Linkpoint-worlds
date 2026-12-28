import test from 'node:test';
import assert from 'node:assert/strict';
import { codedError } from '../src/errors.mjs';

test('codedError returns a plain Error instance with code, message, and stack', () => {
  const err = codedError('INVALID_DID', 'Invalid buyerDid');

  assert.ok(err instanceof Error);
  assert.equal(Object.getPrototypeOf(err), Error.prototype);
  assert.equal(err.name, 'Error');
  assert.equal(err.code, 'INVALID_DID');
  assert.equal(err.message, 'Invalid buyerDid');
  assert.equal(typeof err.stack, 'string');
  assert.ok(err.stack.length > 0);
});

test('codedError omits statusCode property when not provided or undefined', () => {
  const omitted = codedError('EMPTY_CART', 'Cannot checkout an empty cart');
  assert.equal(omitted.statusCode, undefined);
  assert.equal('statusCode' in omitted, false);
  assert.equal(Object.hasOwn(omitted, 'statusCode'), false);

  const explicitUndefined = codedError('EMPTY_CART', 'Cannot checkout an empty cart', undefined);
  assert.equal(explicitUndefined.statusCode, undefined);
  assert.equal('statusCode' in explicitUndefined, false);
  assert.equal(Object.hasOwn(explicitUndefined, 'statusCode'), false);
});

test('codedError sets statusCode when provided', () => {
  const err = codedError(
    'FORBIDDEN_DID_MISMATCH',
    'Authenticated DID does not match requested identity',
    403,
  );

  assert.ok(err instanceof Error);
  assert.equal(err.code, 'FORBIDDEN_DID_MISMATCH');
  assert.equal(err.message, 'Authenticated DID does not match requested identity');
  assert.equal(err.statusCode, 403);
  assert.equal(Object.hasOwn(err, 'statusCode'), true);
  assert.equal('details' in err, false);
});

test('codedError omits details when undefined and attaches structured details when provided', () => {
  const withoutDetails = codedError('EMPTY_CART', 'Cannot checkout an empty cart', 400, undefined);
  assert.equal('details' in withoutDetails, false);
  assert.equal(Object.hasOwn(withoutDetails, 'details'), false);

  const details = {
    listingId: 'lst_123',
    listingTitle: 'Starter Visor',
    cartItemId: 'ci_abc',
    isGift: false,
  };
  const withDetails = codedError(
    'FREEBIE_ALREADY_CLAIMED',
    'You have already claimed "Starter Visor".',
    undefined,
    details,
  );
  assert.equal(withDetails.code, 'FREEBIE_ALREADY_CLAIMED');
  assert.equal('statusCode' in withDetails, false);
  assert.deepEqual(withDetails.details, details);
  assert.equal(Object.hasOwn(withDetails, 'details'), true);
});
