const Alexa = require('ask-sdk-core');
const https = require('https');

const WORKER_BASE_URL = (process.env.WORKER_BASE_URL || '').replace(/\/+$/, '');
const WORKER_SECRET = process.env.ALEXA_WORKER_SECRET || '';

function putCommand(command) {
  return new Promise((resolve, reject) => {
    let target;
    try {
      target = new URL(`${WORKER_BASE_URL}/command`);
    } catch (err) {
      reject(err);
      return;
    }
    const body = JSON.stringify({ command });
    const req = https.request(
      {
        method: 'POST',
        hostname: target.hostname,
        path: `${target.pathname}${target.search}`,
        headers: {
          'Content-Type': 'application/json',
          'Content-Length': Buffer.byteLength(body),
          Authorization: `Bearer ${WORKER_SECRET}`,
        },
      },
      (res) => {
        res.resume();
        if (res.statusCode >= 200 && res.statusCode < 300) {
          resolve();
        } else {
          reject(new Error(`worker responded ${res.statusCode}`));
        }
      },
    );
    req.on('error', reject);
    req.setTimeout(8000, () => req.destroy(new Error('worker request timed out')));
    req.end(body);
  });
}

function takePending(handlerInput) {
  const session = handlerInput.attributesManager.getSessionAttributes();
  const pending = session.pending;
  delete session.pending;
  handlerInput.attributesManager.setSessionAttributes(session);
  return pending;
}

function keepPending(handlerInput, action) {
  const session = handlerInput.attributesManager.getSessionAttributes();
  session.pending = action;
  handlerInput.attributesManager.setSessionAttributes(session);
}

const LaunchRequestHandler = {
  canHandle(handlerInput) {
    return Alexa.getRequestType(handlerInput.requestEnvelope) === 'LaunchRequest';
  },
  handle(handlerInput) {
    return handlerInput.responseBuilder
      .speak('パソコンリモコンです。起動、シャットダウン、再起動ができます。')
      .reprompt('起動、シャットダウン、再起動のどれにしますか。')
      .getResponse();
  },
};

const WakeIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'WakeIntent'
    );
  },
  async handle(handlerInput) {
    try {
      await putCommand('wake');
    } catch (err) {
      return handlerInput.responseBuilder
        .speak('ごめんなさい、命令を送れませんでした。')
        .getResponse();
    }
    return handlerInput.responseBuilder.speak('パソコンを起動します。').getResponse();
  },
};

const ShutdownIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'ShutdownIntent'
    );
  },
  async handle(handlerInput) {
    if (takePending(handlerInput) === 'shutdown') {
      try {
        await putCommand('shutdown');
      } catch (err) {
        return handlerInput.responseBuilder
          .speak('ごめんなさい、命令を送れませんでした。')
          .getResponse();
      }
      return handlerInput.responseBuilder.speak('パソコンをシャットダウンします。').getResponse();
    }
    keepPending(handlerInput, 'shutdown');
    return handlerInput.responseBuilder
      .speak('パソコンをシャットダウンします。よろしいですか。')
      .reprompt('シャットダウンしますか。はいかいいえで答えてください。')
      .getResponse();
  },
};

const RebootIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'RebootIntent'
    );
  },
  async handle(handlerInput) {
    if (takePending(handlerInput) === 'reboot') {
      try {
        await putCommand('reboot');
      } catch (err) {
        return handlerInput.responseBuilder
          .speak('ごめんなさい、命令を送れませんでした。')
          .getResponse();
      }
      return handlerInput.responseBuilder.speak('パソコンを再起動します。').getResponse();
    }
    keepPending(handlerInput, 'reboot');
    return handlerInput.responseBuilder
      .speak('パソコンを再起動します。よろしいですか。')
      .reprompt('再起動しますか。はいかいいえで答えてください。')
      .getResponse();
  },
};

const YesIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'AMAZON.YesIntent'
    );
  },
  async handle(handlerInput) {
    const pending = takePending(handlerInput);
    if (pending === 'shutdown' || pending === 'reboot') {
      try {
        await putCommand(pending);
      } catch (err) {
        return handlerInput.responseBuilder
          .speak('ごめんなさい、命令を送れませんでした。')
          .getResponse();
      }
      const action = pending === 'shutdown' ? 'シャットダウン' : '再起動';
      return handlerInput.responseBuilder.speak(`パソコンを${action}します。`).getResponse();
    }
    return handlerInput.responseBuilder.speak('何も予約されていません。').getResponse();
  },
};

const NoIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'AMAZON.NoIntent'
    );
  },
  handle(handlerInput) {
    takePending(handlerInput);
    return handlerInput.responseBuilder.speak('キャンセルしました。').getResponse();
  },
};

const HelpIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'AMAZON.HelpIntent'
    );
  },
  handle(handlerInput) {
    return handlerInput.responseBuilder
      .speak('パソコンをつけて、消して、再起動して、と言ってください。消すときと再起動するときは確認します。')
      .reprompt('起動、シャットダウン、再起動のどれにしますか。')
      .getResponse();
  },
};

const CancelAndStopIntentHandler = {
  canHandle(handlerInput) {
    const name = Alexa.getIntentName(handlerInput.requestEnvelope);
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      (name === 'AMAZON.CancelIntent' || name === 'AMAZON.StopIntent')
    );
  },
  handle(handlerInput) {
    takePending(handlerInput);
    return handlerInput.responseBuilder.speak('わかりました。').getResponse();
  },
};

const FallbackIntentHandler = {
  canHandle(handlerInput) {
    return (
      Alexa.getRequestType(handlerInput.requestEnvelope) === 'IntentRequest' &&
      Alexa.getIntentName(handlerInput.requestEnvelope) === 'AMAZON.FallbackIntent'
    );
  },
  handle(handlerInput) {
    return handlerInput.responseBuilder
      .speak('すみません、聞き取れませんでした。')
      .reprompt('起動、シャットダウン、再起動のどれにしますか。')
      .getResponse();
  },
};

const SessionEndedRequestHandler = {
  canHandle(handlerInput) {
    return Alexa.getRequestType(handlerInput.requestEnvelope) === 'SessionEndedRequest';
  },
  handle() {
    return { version: '1.0', response: {} };
  },
};

const ErrorHandler = {
  canHandle() {
    return true;
  },
  handle(handlerInput, error) {
    console.error(error);
    return handlerInput.responseBuilder
      .speak('ごめんなさい、エラーになりました。')
      .getResponse();
  },
};

exports.handler = Alexa.SkillBuilders.custom()
  .addRequestHandlers(
    LaunchRequestHandler,
    WakeIntentHandler,
    ShutdownIntentHandler,
    RebootIntentHandler,
    YesIntentHandler,
    NoIntentHandler,
    HelpIntentHandler,
    CancelAndStopIntentHandler,
    FallbackIntentHandler,
    SessionEndedRequestHandler,
  )
  .addErrorHandlers(ErrorHandler)
  .lambda();
