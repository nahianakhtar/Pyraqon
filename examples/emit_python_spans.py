# Sends 20 sample GenAI spans with the official OpenTelemetry Python exporter.
# pip install opentelemetry-sdk opentelemetry-exporter-otlp-proto-http
# python examples/emit_python_spans.py http://127.0.0.1:4318
import sys, time
from opentelemetry import trace
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import SimpleSpanProcessor
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
tp = TracerProvider(); tp.add_span_processor(SimpleSpanProcessor(OTLPSpanExporter(endpoint=sys.argv[1]+"/v1/traces")))
t = tp.get_tracer("check")
for i in range(20):
    with t.start_as_current_span("chat acme-large") as s:
        s.set_attribute("gen_ai.provider.name","acme"); s.set_attribute("gen_ai.request.model","acme-large")
        s.set_attribute("gen_ai.usage.input_tokens",1000+i); s.set_attribute("gen_ai.usage.output_tokens",100)
        s.set_attribute("gen_ai.usage.cache_read.input_tokens",500); s.set_attribute("gen_ai.response.time_to_first_chunk",0.004)
        time.sleep(0.01)
tp.shutdown(); print("sent")
