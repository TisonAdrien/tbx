//! `tbx einvoice` — validate and export XML electronic invoices.
//!
//! Validation is deliberately limited to XML well-formedness, format/profile
//! detection, required-field presence, and a handful of deterministic business
//! rules (dates, currency, totals, line sums, IBAN mod-97, basic VAT shape).
//! It is **not** an official XRechnung, Peppol, Factur-X, UBL, or CII
//! validator and does not run XSD or Schematron validation.
//!
//! Export builds UBL 2.1 or CII XML from an `ai extract` result (or a raw
//! fields object). Factur-X export produces CII XML only; it does not create a
//! PDF/A-3 container or embed the XML as an attachment.

use anyhow::{anyhow, bail, Context as _, Result};
use clap::{Args, Subcommand, ValueEnum};
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use tbx_core::json::emit_json;
use tbx_core::{Context, Tool};

use crate::util::{check_output, read_stdin_string, write_atomic};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const UBL_INVOICE_NS: &str = "urn:oasis:names:specification:ubl:schema:xsd:Invoice-2";
const UBL_CAC_NS: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2";
const UBL_CBC_NS: &str = "urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2";
const CII_RSM_NS: &str = "urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100";
const CII_RAM_NS: &str =
    "urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100";
const CII_UDT_NS: &str = "urn:un:unece:uncefact:data:standard:UnqualifiedDataType:100";

const XRECHNUNG_CUSTOMIZATION_ID: &str =
    "urn:cen.eu:en16931:2017#compliant#urn:xeinkauf.de:kosit:xrechnung_3.0";
const PEPPOL_CUSTOMIZATION_ID: &str =
    "urn:cen.eu:en16931:2017#compliant#urn:fdc:peppol.eu:2017:poacc:billing:3.0";
const PEPPOL_PROFILE_ID: &str = "urn:fdc:peppol.eu:2017:poacc:billing:01:1.0";
const FACTURX_GUIDELINE_ID: &str = "urn:cen.eu:en16931:2017#compliant#urn:factur-x.eu:1p0:basic";

const STRUCTURAL_DISCLAIMER: &str = "structural and basic business-rule checks only; this is not an official XRechnung, Peppol, Factur-X, or UBL validator";
const EXPORT_DISCLAIMER: &str = "generated XML was checked only with basic structural/business rules; it has not been validated against official XSD or Schematron rules";

const LINE_SUM_TOLERANCE: f64 = 0.05;
const TOTALS_TOLERANCE: f64 = 0.02;

const SELLER_OBJECT_KEYS: &[&str] = &["seller", "vendor", "supplier"];
const SELLER_FLAT_NAME_KEYS: &[&str] = &["seller_name", "vendor_name", "supplier_name"];
const SELLER_OBJECT_NAME_KEYS: &[&str] = &[
    "name",
    "legal_name",
    "company_name",
    "party_name",
    "seller_name",
    "vendor_name",
];
const SELLER_FLAT_VAT_KEYS: &[&str] = &[
    "seller_vat_id",
    "seller_vat",
    "seller_tax_id",
    "vendor_vat_id",
    "vendor_vat",
    "supplier_vat_id",
];
const SELLER_FLAT_ADDRESS_KEYS: &[&str] = &["seller_address", "vendor_address", "supplier_address"];

const BUYER_OBJECT_KEYS: &[&str] = &["buyer", "customer", "client"];
const BUYER_FLAT_NAME_KEYS: &[&str] = &["buyer_name", "customer_name", "client_name"];
const BUYER_OBJECT_NAME_KEYS: &[&str] = &[
    "name",
    "legal_name",
    "company_name",
    "party_name",
    "buyer_name",
    "customer_name",
];
const BUYER_FLAT_VAT_KEYS: &[&str] = &[
    "buyer_vat_id",
    "buyer_vat",
    "buyer_tax_id",
    "customer_vat_id",
    "client_vat_id",
    "buyer_tax_number",
];
const BUYER_FLAT_ADDRESS_KEYS: &[&str] = &["buyer_address", "customer_address", "client_address"];

const PARTY_VAT_KEYS: &[&str] = &[
    "vat_id",
    "vat_number",
    "vat",
    "tax_id",
    "tax_number",
    "vatNumber",
    "company_id",
];
const PARTY_ADDRESS_KEYS: &[&str] = &["address", "postal_address", "postalAddress"];

// ---------------------------------------------------------------------------
// CLI types
// ---------------------------------------------------------------------------

/// Subcommands of `tbx einvoice`.
#[derive(Subcommand, Debug, Clone)]
pub enum EinvoiceCmd {
    /// Validate an electronic invoice XML (UBL/CII) with structural and basic business rules
    Validate(EinvoiceValidateArgs),
    /// Generate UBL or CII invoice XML from an ai_extract result or raw invoice fields
    Export(EinvoiceExportArgs),
}

/// Arguments for `tbx einvoice validate`.
#[derive(Args, Debug, Clone)]
pub struct EinvoiceValidateArgs {
    /// XML e-invoice file (UBL Invoice or CII CrossIndustryInvoice)
    pub file: PathBuf,

    /// Expected format/profile (auto detects from the root element, namespaces, and customization ids)
    #[arg(long, value_enum, ignore_case = true, default_value = "auto")]
    pub format: EinvoiceValidateFormat,
}

/// Recognized formats for `tbx einvoice validate`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum EinvoiceValidateFormat {
    /// Detect the format from the document
    Auto,
    /// XRechnung (UBL or CII with an XRechnung customization/guideline id)
    Xrechnung,
    /// Peppol BIS Billing 3.0 (UBL with Peppol customization/profile ids)
    Peppol,
    /// Factur-X / ZUGFeRD (CII with a Factur-X guideline id)
    #[value(name = "factur-x")]
    FacturX,
    /// Plain UBL 2.1 Invoice
    Ubl,
    /// Plain CII CrossIndustryInvoice
    Cii,
}

impl EinvoiceValidateFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Xrechnung => "xrechnung",
            Self::Peppol => "peppol",
            Self::FacturX => "factur-x",
            Self::Ubl => "ubl",
            Self::Cii => "cii",
        }
    }
}

/// Arguments for `tbx einvoice export`.
#[derive(Args, Debug, Clone)]
pub struct EinvoiceExportArgs {
    /// Result JSON: an ai_extract item with `data`/`needs_review`, or a raw invoice fields object; use `-` for stdin
    pub result: PathBuf,

    /// Target output format
    #[arg(long, value_enum, ignore_case = true)]
    pub format: EinvoiceExportFormat,

    /// Output XML file (required)
    #[arg(short = 'o', long = "output", value_name = "PATH")]
    pub output: PathBuf,

    /// Export even if the result is marked needs_review
    #[arg(long)]
    pub force: bool,

    /// Write the XML file (without --apply the command only previews the XML)
    #[arg(long)]
    pub apply: bool,

    /// Replace an existing output file
    #[arg(long)]
    pub overwrite: bool,
}

/// Output formats for `tbx einvoice export`.
#[derive(ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub enum EinvoiceExportFormat {
    /// XRechnung 3.0 (UBL 2.1)
    #[value(name = "xrechnung-ubl", alias = "xrechnung")]
    XrechnungUbl,
    /// Peppol BIS Billing 3.0 (UBL 2.1)
    #[value(name = "peppol-bis", alias = "peppol")]
    PeppolBis,
    /// Plain UBL 2.1 Invoice
    #[value(name = "ubl")]
    Ubl,
    /// Plain CII CrossIndustryInvoice
    #[value(name = "cii")]
    Cii,
    /// Factur-X profile (CII XML only; no PDF/A-3 packaging)
    #[value(name = "factur-x", alias = "facturx")]
    FacturX,
}

impl EinvoiceExportFormat {
    fn as_str(self) -> &'static str {
        match self {
            Self::XrechnungUbl => "xrechnung-ubl",
            Self::PeppolBis => "peppol-bis",
            Self::Ubl => "ubl",
            Self::Cii => "cii",
            Self::FacturX => "factur-x",
        }
    }

    fn validate_target(self) -> EinvoiceValidateFormat {
        match self {
            Self::XrechnungUbl => EinvoiceValidateFormat::Xrechnung,
            Self::PeppolBis => EinvoiceValidateFormat::Peppol,
            Self::Ubl => EinvoiceValidateFormat::Ubl,
            Self::Cii => EinvoiceValidateFormat::Cii,
            Self::FacturX => EinvoiceValidateFormat::FacturX,
        }
    }
}

/// `tbx einvoice` tool implementation.
#[derive(Debug, Clone)]
pub struct EinvoiceTool {
    pub cmd: EinvoiceCmd,
}

impl Tool for EinvoiceTool {
    fn name(&self) -> &'static str {
        "einvoice"
    }

    fn description(&self) -> &'static str {
        "Validate UBL/CII e-invoices and generate XRechnung, Peppol, Factur-X, UBL, or CII XML"
    }

    fn run(&self, ctx: &Context) -> Result<()> {
        match &self.cmd {
            EinvoiceCmd::Validate(args) => run_validate_command(args, ctx),
            EinvoiceCmd::Export(args) => run_export_command(args, ctx),
        }
    }
}

// ---------------------------------------------------------------------------
// Small XML tree parser (quick-xml)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct XmlElement {
    name: String,
    ns: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlElement>,
    text: String,
}

impl XmlElement {
    fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children.iter().find(|child| child.name == name)
    }

    fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a XmlElement> {
        self.children.iter().filter(move |child| child.name == name)
    }

    fn find_path<'a>(&'a self, path: &[&str]) -> Option<&'a XmlElement> {
        let mut current = self;
        for name in path {
            current = current.child(name)?;
        }
        Some(current)
    }

    fn child_text(&self, name: &str) -> Option<String> {
        self.child(name).and_then(node_text)
    }

    fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(key, _)| {
                key == name
                    || key
                        .rsplit_once(':')
                        .map(|(_, local)| local == name)
                        .unwrap_or(false)
            })
            .map(|(_, value)| value.as_str())
    }
}

fn node_text(node: &XmlElement) -> Option<String> {
    let text = node.text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn local_name(qname: &[u8]) -> String {
    let local = qname
        .iter()
        .rposition(|byte| *byte == b':')
        .map(|index| &qname[index + 1..])
        .unwrap_or(qname);
    String::from_utf8_lossy(local).into_owned()
}

fn resolve_namespace(qname: &[u8], scope: &BTreeMap<String, String>) -> String {
    match qname.iter().position(|byte| *byte == b':') {
        Some(index) => {
            let prefix = String::from_utf8_lossy(&qname[..index]);
            scope.get(prefix.as_ref()).cloned().unwrap_or_default()
        }
        None => scope.get("").cloned().unwrap_or_default(),
    }
}

fn start_element_scope(
    element: &BytesStart<'_>,
    parent: Option<&BTreeMap<String, String>>,
) -> Result<BTreeMap<String, String>> {
    let mut scope = parent.cloned().unwrap_or_default();
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| anyhow!("invalid XML attribute: {error}"))?;
        let key = attribute.key.as_ref();
        if key == b"xmlns" || key.starts_with(b"xmlns:") {
            let value = attribute
                .unescape_value()
                .map_err(|error| anyhow!("invalid XML namespace declaration: {error}"))?
                .into_owned();
            if key == b"xmlns" {
                scope.insert(String::new(), value);
            } else {
                scope.insert(String::from_utf8_lossy(&key[6..]).into_owned(), value);
            }
        }
    }
    Ok(scope)
}

fn build_xml_element(
    element: &BytesStart<'_>,
    scope: &BTreeMap<String, String>,
) -> Result<XmlElement> {
    let raw_name = element.name().as_ref().to_vec();
    let name = local_name(&raw_name);
    let ns = resolve_namespace(&raw_name, scope);
    let mut attrs = Vec::new();
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| anyhow!("invalid XML attribute: {error}"))?;
        let key = attribute.key.as_ref();
        if key == b"xmlns" || key.starts_with(b"xmlns:") {
            continue;
        }
        let value = attribute
            .unescape_value()
            .map_err(|error| anyhow!("invalid XML attribute value: {error}"))?
            .into_owned();
        attrs.push((String::from_utf8_lossy(key).into_owned(), value));
    }
    Ok(XmlElement {
        name,
        ns,
        attrs,
        children: Vec::new(),
        text: String::new(),
    })
}

/// Parse XML into a minimal element tree. DOCTYPE declarations are rejected
/// (no DTD/entity expansion; e-invoices never need them).
fn parse_xml_document(xml: &str) -> Result<XmlElement> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut stack: Vec<XmlElement> = Vec::new();
    let mut namespace_stack: Vec<BTreeMap<String, String>> = Vec::new();
    let mut root: Option<XmlElement> = None;

    loop {
        let event = reader
            .read_event()
            .map_err(|error| anyhow!("XML parse error: {error}"))?;
        match event {
            Event::Start(start) => {
                if stack.is_empty() && root.is_some() {
                    bail!("XML document has more than one root element");
                }
                let scope = start_element_scope(&start, namespace_stack.last())?;
                let element = build_xml_element(&start, &scope)?;
                namespace_stack.push(scope);
                stack.push(element);
            }
            Event::Empty(empty) => {
                if stack.is_empty() && root.is_some() {
                    bail!("XML document has more than one root element");
                }
                let scope = start_element_scope(&empty, namespace_stack.last())?;
                let element = build_xml_element(&empty, &scope)?;
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                } else {
                    root = Some(element);
                }
            }
            Event::End(_) => {
                let element = stack
                    .pop()
                    .ok_or_else(|| anyhow!("XML document has an unmatched closing tag"))?;
                namespace_stack.pop();
                if let Some(parent) = stack.last_mut() {
                    parent.children.push(element);
                } else if root.is_some() {
                    bail!("XML document has more than one root element");
                } else {
                    root = Some(element);
                }
            }
            Event::Text(text) => {
                let unescaped = text
                    .unescape()
                    .map_err(|error| anyhow!("invalid XML text: {error}"))?;
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&unescaped);
                } else if !unescaped.trim().is_empty() {
                    bail!("XML document has text outside the root element");
                }
            }
            Event::CData(data) => {
                let text = String::from_utf8_lossy(data.as_ref()).into_owned();
                if let Some(parent) = stack.last_mut() {
                    parent.text.push_str(&text);
                } else if !text.trim().is_empty() {
                    bail!("XML document has text outside the root element");
                }
            }
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) => {}
            Event::DocType(_) => {
                bail!("DOCTYPE declarations are not supported in e-invoice XML");
            }
            Event::Eof => break,
        }
    }

    if !stack.is_empty() {
        bail!("XML document has unclosed elements");
    }
    root.ok_or_else(|| anyhow!("XML document has no root element"))
}

// ---------------------------------------------------------------------------
// Format detection and report types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RootKind {
    UblInvoice,
    Cii,
}

#[derive(Debug, Clone)]
struct InvoiceIssue {
    code: &'static str,
    message: String,
    path: Option<String>,
}

impl InvoiceIssue {
    fn new(code: &'static str, message: impl Into<String>, path: Option<String>) -> Self {
        Self {
            code,
            message: message.into(),
            path,
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "code": self.code,
            "message": self.message,
            "path": self.path,
        })
    }
}

/// Report returned by `tbx einvoice validate`.
#[derive(Debug, Clone)]
struct InvoiceReport {
    file: String,
    format: String,
    errors: Vec<InvoiceIssue>,
    warnings: Vec<String>,
    fields: Value,
}

impl InvoiceReport {
    fn valid(&self) -> bool {
        self.errors.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({
            "file": self.file,
            "format": self.format,
            "valid": self.valid(),
            "errors": self.errors.iter().map(InvoiceIssue::to_json).collect::<Vec<_>>(),
            "warnings": self.warnings,
            "fields": self.fields,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct Party {
    name: Option<String>,
    vat_id: Option<String>,
    address: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct InvoiceLine {
    description: Option<String>,
    quantity: Option<f64>,
    unit_code: Option<String>,
    unit_price: Option<f64>,
    amount: Option<f64>,
}

#[derive(Debug, Clone, Default)]
struct InvoiceFields {
    invoice_number: Option<String>,
    invoice_date: Option<String>,
    due_date: Option<String>,
    currency: Option<String>,
    seller: Party,
    buyer: Party,
    subtotal: Option<f64>,
    tax: Option<f64>,
    total: Option<f64>,
    lines: Vec<InvoiceLine>,
    iban: Option<String>,
    payment_reference: Option<String>,
}

impl InvoiceFields {
    fn party_json(party: &Party) -> Value {
        json!({
            "name": party.name,
            "vat_id": party.vat_id,
            "address": party.address,
        })
    }

    fn to_json(&self) -> Value {
        json!({
            "invoice_number": self.invoice_number,
            "invoice_date": self.invoice_date,
            "due_date": self.due_date,
            "currency": self.currency,
            "seller": Self::party_json(&self.seller),
            "buyer": Self::party_json(&self.buyer),
            "subtotal": self.subtotal,
            "tax": self.tax,
            "total": self.total,
            "lines": self.lines.iter().map(|line| json!({
                "description": line.description,
                "quantity": line.quantity,
                "unit_code": line.unit_code,
                "unit_price": line.unit_price,
                "amount": line.amount,
            })).collect::<Vec<_>>(),
            "iban": self.iban,
            "payment_reference": self.payment_reference,
        })
    }
}

fn classify_root(root: &XmlElement) -> std::result::Result<(RootKind, Vec<String>), InvoiceIssue> {
    let mut warnings = Vec::new();
    match root.name.as_str() {
        "Invoice" => {
            if root.ns.is_empty() {
                warnings.push(format!(
                    "root <Invoice> has no namespace declaration; expected '{UBL_INVOICE_NS}'"
                ));
                Ok((RootKind::UblInvoice, warnings))
            } else if root.ns == UBL_INVOICE_NS {
                Ok((RootKind::UblInvoice, warnings))
            } else {
                Err(InvoiceIssue::new(
                    "unsupported_root",
                    format!(
                        "root <Invoice> uses namespace '{}', expected the UBL Invoice namespace '{UBL_INVOICE_NS}'",
                        root.ns
                    ),
                    Some("root".to_string()),
                ))
            }
        }
        "CrossIndustryInvoice" => {
            if root.ns.is_empty() {
                warnings.push(format!(
                    "root <CrossIndustryInvoice> has no namespace declaration; expected '{CII_RSM_NS}'"
                ));
                Ok((RootKind::Cii, warnings))
            } else if root.ns.contains("CrossIndustryInvoice") {
                Ok((RootKind::Cii, warnings))
            } else {
                Err(InvoiceIssue::new(
                    "unsupported_root",
                    format!(
                        "root <CrossIndustryInvoice> uses namespace '{}', expected a CII CrossIndustryInvoice namespace",
                        root.ns
                    ),
                    Some("root".to_string()),
                ))
            }
        }
        other => Err(InvoiceIssue::new(
            "unsupported_root",
            format!(
                "unsupported root element <{other}>; expected UBL <Invoice> or CII <CrossIndustryInvoice>"
            ),
            Some("root".to_string()),
        )),
    }
}

fn collect_profile_markers(root: &XmlElement, kind: RootKind) -> Vec<String> {
    let mut markers = Vec::new();
    match kind {
        RootKind::UblInvoice => {
            for child in &root.children {
                if child.name == "CustomizationID" || child.name == "ProfileID" {
                    if let Some(text) = node_text(child) {
                        markers.push(text);
                    }
                }
            }
        }
        RootKind::Cii => {
            if let Some(context) = root.child("ExchangedDocumentContext") {
                for parameter in &context.children {
                    if let Some(text) = parameter.child_text("ID") {
                        markers.push(text);
                    }
                }
            }
        }
    }
    markers
}

fn marker_contains(markers: &[String], needle: &str) -> bool {
    markers
        .iter()
        .any(|marker| marker.to_ascii_lowercase().contains(needle))
}

fn contains_any(marker: &[String], needles: &[&str]) -> bool {
    needles.iter().any(|needle| marker_contains(marker, needle))
}

fn detect_format(
    kind: RootKind,
    markers: &[String],
    warnings: &mut Vec<String>,
) -> EinvoiceValidateFormat {
    match kind {
        RootKind::UblInvoice => {
            if marker_contains(markers, "xrechnung") {
                EinvoiceValidateFormat::Xrechnung
            } else if marker_contains(markers, "peppol") {
                EinvoiceValidateFormat::Peppol
            } else {
                if contains_any(markers, &["factur-x", "facturx"]) {
                    warnings.push(
                        "a Factur-X guideline marker was found on a UBL Invoice; Factur-X is CII-based, treating the document as UBL"
                            .to_string(),
                    );
                }
                EinvoiceValidateFormat::Ubl
            }
        }
        RootKind::Cii => {
            if marker_contains(markers, "xrechnung") {
                EinvoiceValidateFormat::Xrechnung
            } else if contains_any(markers, &["factur-x", "facturx"]) {
                EinvoiceValidateFormat::FacturX
            } else {
                if marker_contains(markers, "peppol") {
                    warnings.push(
                        "a Peppol marker was found on a CII document; Peppol BIS Billing is UBL-based, treating the document as CII"
                            .to_string(),
                    );
                }
                EinvoiceValidateFormat::Cii
            }
        }
    }
}

fn report_format_label(
    requested: EinvoiceValidateFormat,
    detected: Option<EinvoiceValidateFormat>,
) -> String {
    match requested {
        EinvoiceValidateFormat::Auto => detected
            .map(EinvoiceValidateFormat::as_str)
            .unwrap_or("unknown")
            .to_string(),
        other => other.as_str().to_string(),
    }
}

fn format_mismatch(label: &str, expected: &str, root: &XmlElement) -> InvoiceIssue {
    InvoiceIssue::new(
        "format_mismatch",
        format!(
            "format '{label}' requires a {expected} document, but the root element is <{}>",
            root.name
        ),
        Some("root".to_string()),
    )
}

fn format_profile_issue(label: &str, expected: &str) -> InvoiceIssue {
    InvoiceIssue::new(
        "format_profile",
        format!("format '{label}' requires {expected}, but none was found"),
        Some("profile".to_string()),
    )
}

fn looks_like_pdf(bytes: &[u8]) -> bool {
    let mut index = 0;
    while index < bytes.len()
        && (bytes[index].is_ascii_whitespace()
            || bytes[index] == 0xEF
            || bytes[index] == 0xBB
            || bytes[index] == 0xBF)
    {
        index += 1;
    }
    bytes[index..].starts_with(b"%PDF-")
}

fn error_report(
    file: &str,
    format: String,
    errors: Vec<InvoiceIssue>,
    warnings: Vec<String>,
) -> InvoiceReport {
    InvoiceReport {
        file: file.to_string(),
        format,
        errors,
        warnings,
        fields: json!({}),
    }
}

// ---------------------------------------------------------------------------
// Validation
// ---------------------------------------------------------------------------

fn validate_file(path: &Path, requested: EinvoiceValidateFormat) -> Result<InvoiceReport> {
    let file = path.display().to_string();
    let bytes = fs::read(path).with_context(|| format!("failed to read {file}"))?;

    if looks_like_pdf(&bytes) {
        let format = match requested {
            EinvoiceValidateFormat::Auto => "pdf".to_string(),
            other => other.as_str().to_string(),
        };
        return Ok(error_report(
            &file,
            format,
            vec![InvoiceIssue::new(
                "pdf_unsupported",
                "Factur-X PDF embedded XML is not supported; extract the XML from the PDF first",
                None,
            )],
            vec![STRUCTURAL_DISCLAIMER.to_string()],
        ));
    }

    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            return Ok(error_report(
                &file,
                report_format_label(requested, None),
                vec![InvoiceIssue::new(
                    "xml_not_utf8",
                    "invoice XML is not valid UTF-8",
                    None,
                )],
                vec![STRUCTURAL_DISCLAIMER.to_string()],
            ));
        }
    };
    let text = if let Some(stripped) = text.strip_prefix('\u{feff}') {
        stripped
    } else {
        text.as_str()
    };
    Ok(validate_invoice_xml(text, requested, &file))
}

fn validate_invoice_xml(xml: &str, requested: EinvoiceValidateFormat, file: &str) -> InvoiceReport {
    let mut warnings = vec![STRUCTURAL_DISCLAIMER.to_string()];

    let root = match parse_xml_document(xml) {
        Ok(root) => root,
        Err(error) => {
            return error_report(
                file,
                report_format_label(requested, None),
                vec![InvoiceIssue::new(
                    "xml_malformed",
                    format!("malformed XML: {error}"),
                    None,
                )],
                warnings,
            );
        }
    };

    let (kind, root_warnings) = match classify_root(&root) {
        Ok(value) => value,
        Err(issue) => {
            return error_report(
                file,
                report_format_label(requested, None),
                vec![issue],
                warnings,
            );
        }
    };
    warnings.extend(root_warnings);

    let markers = collect_profile_markers(&root, kind);
    let detected = detect_format(kind, &markers, &mut warnings);
    let format_label = report_format_label(requested, Some(detected));

    if requested != EinvoiceValidateFormat::Auto && requested != detected {
        warnings.push(format!(
            "requested format '{}' but the document appears to be '{}'; validating against the requested format",
            requested.as_str(),
            detected.as_str()
        ));
    }

    let mut errors = Vec::new();
    match requested {
        EinvoiceValidateFormat::Auto => {}
        EinvoiceValidateFormat::Ubl => {
            if kind != RootKind::UblInvoice {
                errors.push(format_mismatch("ubl", "UBL <Invoice>", &root));
            }
        }
        EinvoiceValidateFormat::Cii => {
            if kind != RootKind::Cii {
                errors.push(format_mismatch("cii", "CII <CrossIndustryInvoice>", &root));
            }
        }
        EinvoiceValidateFormat::Peppol => {
            if kind != RootKind::UblInvoice {
                errors.push(format_mismatch("peppol", "UBL <Invoice>", &root));
            } else if !marker_contains(&markers, "peppol") {
                errors.push(format_profile_issue(
                    "peppol",
                    "a Peppol BIS Billing 3.0 customization/profile identifier",
                ));
            }
        }
        EinvoiceValidateFormat::Xrechnung => {
            if !marker_contains(&markers, "xrechnung") {
                errors.push(format_profile_issue(
                    "xrechnung",
                    "an XRechnung customization or guideline identifier",
                ));
            }
        }
        EinvoiceValidateFormat::FacturX => {
            if kind != RootKind::Cii {
                errors.push(format_mismatch(
                    "factur-x",
                    "CII <CrossIndustryInvoice>",
                    &root,
                ));
            } else if !contains_any(&markers, &["factur-x", "facturx"]) {
                errors.push(format_profile_issue(
                    "factur-x",
                    "a Factur-X/ZUGFeRD guideline identifier",
                ));
            }
        }
    }

    let (fields, extraction_errors) = match kind {
        RootKind::UblInvoice => extract_ubl_fields(&root),
        RootKind::Cii => extract_cii_fields(&root),
    };
    errors.extend(extraction_errors);
    validate_invoice_fields(&fields, &mut errors, &mut warnings);

    InvoiceReport {
        file: file.to_string(),
        format: format_label,
        errors,
        warnings,
        fields: fields.to_json(),
    }
}

fn has_issue_at(errors: &[InvoiceIssue], path: &str) -> bool {
    errors
        .iter()
        .any(|issue| issue.path.as_deref() == Some(path))
}

fn parse_finite_number(text: &str) -> Option<f64> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn parse_number_node(
    node: &XmlElement,
    field_path: &str,
    issues: &mut Vec<InvoiceIssue>,
) -> Option<f64> {
    let text = node_text(node)?;
    match parse_finite_number(&text) {
        Some(value) => Some(value),
        None => {
            issues.push(InvoiceIssue::new(
                "invalid_number",
                format!("{field_path} value '{text}' is not a valid number"),
                Some(field_path.to_string()),
            ));
            None
        }
    }
}

fn number_at_path(
    root: &XmlElement,
    path: &[&str],
    field_path: &str,
    issues: &mut Vec<InvoiceIssue>,
) -> Option<f64> {
    let node = root.find_path(path)?;
    parse_number_node(node, field_path, issues)
}

fn normalize_cii_date(value: String) -> String {
    let trimmed = value.trim();
    if trimmed.len() == 8 && trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        format!("{}-{}-{}", &trimmed[0..4], &trimmed[4..6], &trimmed[6..8])
    } else {
        trimmed.to_string()
    }
}

fn extract_ubl_address(party: &XmlElement) -> Option<String> {
    let address = party.child("PostalAddress")?;
    let mut parts: Vec<String> = [
        "StreetName",
        "AdditionalStreetAddressLine",
        "CityName",
        "PostalZone",
    ]
    .iter()
    .filter_map(|name| address.child_text(name))
    .collect();
    if let Some(country) = address
        .find_path(&["Country", "IdentificationCode"])
        .and_then(node_text)
    {
        parts.push(country);
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

fn extract_ubl_party(party: &XmlElement) -> Party {
    let name = party
        .find_path(&["PartyName", "Name"])
        .and_then(node_text)
        .or_else(|| {
            party
                .find_path(&["PartyLegalEntity", "RegistrationName"])
                .and_then(node_text)
        });
    let vat_id = party
        .find_path(&["PartyTaxScheme", "CompanyID"])
        .and_then(node_text);
    let address = extract_ubl_address(party);
    Party {
        name,
        vat_id,
        address,
    }
}

fn extract_ubl_fields(root: &XmlElement) -> (InvoiceFields, Vec<InvoiceIssue>) {
    let mut issues = Vec::new();
    let mut fields = InvoiceFields {
        invoice_number: root.child_text("ID"),
        invoice_date: root.child_text("IssueDate"),
        due_date: root
            .child_text("DueDate")
            .or_else(|| root.child_text("PaymentDueDate")),
        currency: root.child_text("DocumentCurrencyCode"),
        ..InvoiceFields::default()
    };

    if let Some(party) = root.find_path(&["AccountingSupplierParty", "Party"]) {
        fields.seller = extract_ubl_party(party);
    }
    if let Some(party) = root.find_path(&["AccountingCustomerParty", "Party"]) {
        fields.buyer = extract_ubl_party(party);
    }

    fields.subtotal = number_at_path(
        root,
        &["LegalMonetaryTotal", "LineExtensionAmount"],
        "subtotal",
        &mut issues,
    );
    fields.tax = number_at_path(root, &["TaxTotal", "TaxAmount"], "tax", &mut issues);
    fields.total = number_at_path(
        root,
        &["LegalMonetaryTotal", "TaxInclusiveAmount"],
        "total",
        &mut issues,
    );

    fields.iban = root.children_named("PaymentMeans").find_map(|means| {
        means
            .find_path(&["PayeeFinancialAccount", "ID"])
            .and_then(node_text)
    });
    fields.payment_reference = root
        .children_named("PaymentMeans")
        .find_map(|means| means.child_text("PaymentID"));

    for (index, line) in root.children_named("InvoiceLine").enumerate() {
        let prefix = format!("lines[{index}]");
        let quantity_node = line.child("InvoicedQuantity");
        fields.lines.push(InvoiceLine {
            description: line.find_path(&["Item", "Name"]).and_then(node_text),
            quantity: number_at_path(
                line,
                &["InvoicedQuantity"],
                &format!("{prefix}.quantity"),
                &mut issues,
            ),
            unit_code: quantity_node
                .and_then(|node| node.attr("unitCode"))
                .map(str::to_string),
            unit_price: number_at_path(
                line,
                &["Price", "PriceAmount"],
                &format!("{prefix}.unit_price"),
                &mut issues,
            ),
            amount: number_at_path(
                line,
                &["LineExtensionAmount"],
                &format!("{prefix}.amount"),
                &mut issues,
            ),
        });
    }

    (fields, issues)
}

fn extract_cii_address(party: &XmlElement) -> Option<String> {
    let address = party.child("PostalTradeAddress")?;
    let parts: Vec<String> = [
        "LineOne",
        "LineTwo",
        "LineThree",
        "CityName",
        "PostcodeCode",
        "CountryID",
    ]
    .iter()
    .filter_map(|name| address.child_text(name))
    .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(", "))
    }
}

fn extract_cii_party(party: &XmlElement) -> Party {
    Party {
        name: party.child_text("Name"),
        vat_id: party
            .find_path(&["SpecifiedTaxRegistration", "ID"])
            .and_then(node_text),
        address: extract_cii_address(party),
    }
}

fn extract_cii_tax(settlement: Option<&XmlElement>, issues: &mut Vec<InvoiceIssue>) -> Option<f64> {
    let settlement = settlement?;
    if let Some(node) = settlement.find_path(&[
        "SpecifiedTradeSettlementHeaderMonetarySummation",
        "TaxTotalAmount",
    ]) {
        return parse_number_node(node, "tax", issues);
    }
    let mut total = 0.0;
    let mut found = false;
    for tax in settlement.children_named("ApplicableTradeTax") {
        if let Some(node) = tax.child("CalculatedAmount") {
            if let Some(value) = parse_number_node(node, "tax", issues) {
                total += value;
                found = true;
            }
        }
    }
    if found {
        Some(total)
    } else {
        None
    }
}

fn extract_cii_fields(root: &XmlElement) -> (InvoiceFields, Vec<InvoiceIssue>) {
    let mut issues = Vec::new();
    let mut fields = InvoiceFields {
        invoice_number: root
            .find_path(&["ExchangedDocument", "ID"])
            .and_then(node_text),
        invoice_date: root
            .find_path(&["ExchangedDocument", "IssueDateTime", "DateTimeString"])
            .and_then(node_text)
            .map(normalize_cii_date),
        currency: root
            .find_path(&[
                "SupplyChainTradeTransaction",
                "ApplicableHeaderTradeSettlement",
                "InvoiceCurrencyCode",
            ])
            .and_then(node_text),
        ..InvoiceFields::default()
    };

    let transaction = root.child("SupplyChainTradeTransaction");
    let settlement =
        transaction.and_then(|transaction| transaction.child("ApplicableHeaderTradeSettlement"));

    if let Some(agreement) =
        transaction.and_then(|transaction| transaction.child("ApplicableHeaderTradeAgreement"))
    {
        if let Some(party) = agreement.child("SellerTradeParty") {
            fields.seller = extract_cii_party(party);
        }
        if let Some(party) = agreement.child("BuyerTradeParty") {
            fields.buyer = extract_cii_party(party);
        }
    }

    if let Some(settlement) = settlement {
        fields.due_date = settlement
            .find_path(&[
                "SpecifiedTradePaymentTerms",
                "DueDateDateTime",
                "DateTimeString",
            ])
            .and_then(node_text)
            .map(normalize_cii_date);
        fields.subtotal = number_at_path(
            settlement,
            &[
                "SpecifiedTradeSettlementHeaderMonetarySummation",
                "LineTotalAmount",
            ],
            "subtotal",
            &mut issues,
        );
        fields.tax = extract_cii_tax(Some(settlement), &mut issues);
        fields.total = number_at_path(
            settlement,
            &[
                "SpecifiedTradeSettlementHeaderMonetarySummation",
                "GrandTotalAmount",
            ],
            "total",
            &mut issues,
        );
        fields.iban = settlement
            .children_named("SpecifiedTradeSettlementPaymentMeans")
            .find_map(|means| {
                means
                    .find_path(&["PayeePartyCreditorFinancialAccount", "IBANID"])
                    .and_then(node_text)
            });
        fields.payment_reference = settlement.child_text("PaymentReference").or_else(|| {
            settlement
                .find_path(&["SpecifiedTradePaymentTerms", "PaymentReference"])
                .and_then(node_text)
        });
    }

    if let Some(transaction) = transaction {
        for (index, line) in transaction
            .children_named("IncludedSupplyChainTradeLineItem")
            .enumerate()
        {
            let prefix = format!("lines[{index}]");
            let quantity_node = line.find_path(&["SpecifiedLineTradeDelivery", "BilledQuantity"]);
            fields.lines.push(InvoiceLine {
                description: line
                    .find_path(&["SpecifiedTradeProduct", "Name"])
                    .and_then(node_text),
                quantity: number_at_path(
                    line,
                    &["SpecifiedLineTradeDelivery", "BilledQuantity"],
                    &format!("{prefix}.quantity"),
                    &mut issues,
                ),
                unit_code: quantity_node
                    .and_then(|node| node.attr("unitCode"))
                    .map(str::to_string),
                unit_price: number_at_path(
                    line,
                    &[
                        "SpecifiedLineTradeAgreement",
                        "NetPriceProductTradePrice",
                        "ChargeAmount",
                    ],
                    &format!("{prefix}.unit_price"),
                    &mut issues,
                ),
                amount: number_at_path(
                    line,
                    &[
                        "SpecifiedLineTradeSettlement",
                        "SpecifiedTradeSettlementLineMonetarySummation",
                        "LineTotalAmount",
                    ],
                    &format!("{prefix}.amount"),
                    &mut issues,
                ),
            });
        }
    }

    (fields, issues)
}

fn is_iso_date(value: &str) -> bool {
    if value.len() != 10 || !value.is_ascii() {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let year = match value[0..4].parse::<i32>() {
        Ok(year) => year,
        Err(_) => return false,
    };
    let month = match value[5..7].parse::<u32>() {
        Ok(month) => month,
        Err(_) => return false,
    };
    let day = match value[8..10].parse::<u32>() {
        Ok(day) => day,
        Err(_) => return false,
    };
    chrono::NaiveDate::from_ymd_opt(year, month, day).is_some()
}

fn is_currency_code(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_uppercase())
}

fn looks_like_vat(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.len() < 4 {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if !bytes[0].is_ascii_alphabetic() || !bytes[1].is_ascii_alphabetic() {
        return false;
    }
    bytes[2..]
        .iter()
        .filter(|byte| byte.is_ascii_digit())
        .count()
        >= 2
}

fn is_valid_iban(iban: &str) -> bool {
    let compact: String = iban
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect::<String>()
        .to_ascii_uppercase();
    if compact.len() < 15 || compact.len() > 34 {
        return false;
    }
    let bytes = compact.as_bytes();
    if !bytes[0].is_ascii_alphabetic() || !bytes[1].is_ascii_alphabetic() {
        return false;
    }
    if !bytes[2..4].iter().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let rearranged = format!("{}{}", &compact[4..], &compact[..4]);
    let mut remainder: u32 = 0;
    for character in rearranged.chars() {
        if character.is_ascii_digit() {
            remainder = (remainder * 10 + character.to_digit(10).unwrap_or(0)) % 97;
        } else if character.is_ascii_alphabetic() {
            let value = character.to_ascii_uppercase() as u32 - 'A' as u32 + 10;
            remainder = (remainder * 100 + value) % 97;
        } else {
            return false;
        }
    }
    remainder == 1
}

fn within_tolerance(left: f64, right: f64, tolerance: f64) -> bool {
    (left - right).abs() <= tolerance + 1e-9
}

fn require_number(value: Option<f64>, path: &str, label: &str, errors: &mut Vec<InvoiceIssue>) {
    if value.is_none() && !has_issue_at(errors, path) {
        errors.push(InvoiceIssue::new(
            "missing_field",
            format!("{label} is missing"),
            Some(path.to_string()),
        ));
    }
}

fn check_non_negative(value: Option<f64>, path: &str, label: &str, errors: &mut Vec<InvoiceIssue>) {
    if let Some(value) = value {
        if value < -1e-9 {
            errors.push(InvoiceIssue::new(
                "negative_amount",
                format!("{label} must not be negative (got {value:.2})"),
                Some(path.to_string()),
            ));
        }
    }
}

fn validate_invoice_fields(
    fields: &InvoiceFields,
    errors: &mut Vec<InvoiceIssue>,
    warnings: &mut Vec<String>,
) {
    if fields.invoice_number.is_none() {
        errors.push(InvoiceIssue::new(
            "missing_field",
            "invoice number is missing",
            Some("invoice_number".to_string()),
        ));
    }
    match &fields.invoice_date {
        None => errors.push(InvoiceIssue::new(
            "missing_field",
            "invoice issue date is missing",
            Some("invoice_date".to_string()),
        )),
        Some(date) if !is_iso_date(date) => errors.push(InvoiceIssue::new(
            "invalid_date",
            format!("invoice_date '{date}' is not an ISO date (YYYY-MM-DD)"),
            Some("invoice_date".to_string()),
        )),
        _ => {}
    }
    if let Some(date) = &fields.due_date {
        if !is_iso_date(date) {
            errors.push(InvoiceIssue::new(
                "invalid_date",
                format!("due_date '{date}' is not an ISO date (YYYY-MM-DD)"),
                Some("due_date".to_string()),
            ));
        }
    }
    match &fields.currency {
        None => errors.push(InvoiceIssue::new(
            "missing_field",
            "invoice currency is missing",
            Some("currency".to_string()),
        )),
        Some(currency) if !is_currency_code(currency) => errors.push(InvoiceIssue::new(
            "invalid_currency",
            format!("currency '{currency}' is not a three-letter uppercase ISO 4217 code"),
            Some("currency".to_string()),
        )),
        _ => {}
    }
    if fields.seller.name.is_none() {
        errors.push(InvoiceIssue::new(
            "missing_field",
            "seller name is missing",
            Some("seller.name".to_string()),
        ));
    }
    if fields.buyer.name.is_none() {
        errors.push(InvoiceIssue::new(
            "missing_field",
            "buyer name is missing",
            Some("buyer.name".to_string()),
        ));
    }

    require_number(
        fields.subtotal,
        "subtotal",
        "subtotal (line extension amount)",
        errors,
    );
    require_number(fields.tax, "tax", "tax total", errors);
    require_number(fields.total, "total", "invoice total", errors);
    check_non_negative(fields.subtotal, "subtotal", "subtotal", errors);
    check_non_negative(fields.tax, "tax", "tax total", errors);
    check_non_negative(fields.total, "total", "invoice total", errors);

    if fields.lines.is_empty() {
        errors.push(InvoiceIssue::new(
            "no_lines",
            "invoice must contain at least one line",
            Some("lines".to_string()),
        ));
    }

    let mut all_amounts = !fields.lines.is_empty();
    for (index, line) in fields.lines.iter().enumerate() {
        let prefix = format!("lines[{index}]");
        let display_index = index + 1;
        if line.description.is_none() {
            errors.push(InvoiceIssue::new(
                "missing_field",
                format!("line {display_index} has no description"),
                Some(format!("{prefix}.description")),
            ));
        }
        require_number(
            line.quantity,
            &format!("{prefix}.quantity"),
            &format!("line {display_index} quantity"),
            errors,
        );
        require_number(
            line.unit_price,
            &format!("{prefix}.unit_price"),
            &format!("line {display_index} unit price"),
            errors,
        );
        if line.amount.is_none() {
            all_amounts = false;
        }
        require_number(
            line.amount,
            &format!("{prefix}.amount"),
            &format!("line {display_index} amount"),
            errors,
        );
    }

    if all_amounts {
        let sum: f64 = fields.lines.iter().filter_map(|line| line.amount).sum();
        if let Some(subtotal) = fields.subtotal {
            if !within_tolerance(sum, subtotal, LINE_SUM_TOLERANCE) {
                errors.push(InvoiceIssue::new(
                    "line_sum_mismatch",
                    format!(
                        "line amounts sum to {sum:.2} but subtotal is {subtotal:.2} (tolerance {LINE_SUM_TOLERANCE:.2})"
                    ),
                    Some("subtotal".to_string()),
                ));
            }
        }
    }

    if let (Some(subtotal), Some(tax), Some(total)) = (fields.subtotal, fields.tax, fields.total) {
        if !within_tolerance(subtotal + tax, total, TOTALS_TOLERANCE) {
            errors.push(InvoiceIssue::new(
                "totals_mismatch",
                format!(
                    "subtotal {subtotal:.2} + tax {tax:.2} = {:.2} but total is {total:.2} (tolerance {TOTALS_TOLERANCE:.2})",
                    subtotal + tax
                ),
                Some("total".to_string()),
            ));
        }
    }

    if let Some(iban) = &fields.iban {
        if !is_valid_iban(iban) {
            errors.push(InvoiceIssue::new(
                "invalid_iban",
                format!("IBAN '{iban}' is not valid (format or mod-97 check failed)"),
                Some("iban".to_string()),
            ));
        }
    }

    if let Some(vat) = &fields.seller.vat_id {
        if !looks_like_vat(vat) {
            warnings.push(format!(
                "seller VAT ID '{vat}' does not match the basic two-letter-prefix VAT format"
            ));
        }
    }
    if let Some(vat) = &fields.buyer.vat_id {
        if !looks_like_vat(vat) {
            warnings.push(format!(
                "buyer VAT ID '{vat}' does not match the basic two-letter-prefix VAT format"
            ));
        }
    }
}

fn run_validate_command(args: &EinvoiceValidateArgs, ctx: &Context) -> Result<()> {
    let report = validate_file(&args.file, args.format)?;
    let value = report.to_json();
    let error_summary = if report.valid() {
        None
    } else {
        Some(format!(
            "e-invoice validation failed: {} error(s)",
            report.errors.len()
        ))
    };
    if ctx.json {
        let envelope_errors = error_summary.iter().cloned().collect::<Vec<String>>();
        emit_json(&value, report.valid(), &report.warnings, &envelope_errors);
    } else {
        println!(
            "{}",
            serde_json::to_string_pretty(&value)
                .context("serialize e-invoice validation report")?
        );
    }
    if let Some(summary) = error_summary {
        bail!(summary);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Export: input parsing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct ExportLine {
    description: String,
    quantity: f64,
    unit_code: String,
    unit_price: f64,
    amount: f64,
}

#[derive(Debug, Clone, Default)]
struct AddressInput {
    line1: Option<String>,
    line2: Option<String>,
    city: Option<String>,
    postal_code: Option<String>,
    country: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct PartyInput {
    name: String,
    vat_id: Option<String>,
    address: Option<AddressInput>,
}

#[derive(Debug, Clone)]
struct InvoiceInput {
    invoice_number: String,
    invoice_date: String,
    due_date: Option<String>,
    currency: String,
    seller: PartyInput,
    buyer: PartyInput,
    subtotal: f64,
    tax: f64,
    total: f64,
    tax_rate: f64,
    tax_category: String,
    lines: Vec<ExportLine>,
    iban: Option<String>,
    payment_reference: Option<String>,
}

#[derive(Debug, Clone)]
struct GeneratedInvoice {
    format: EinvoiceExportFormat,
    invoice_number: String,
    xml: String,
    warnings: Vec<String>,
}

fn result_fields_and_review(value: &Value) -> Result<(&Map<String, Value>, bool)> {
    let object = value.as_object().ok_or_else(|| {
        anyhow!("result JSON must be an object (an ai_extract item or a raw invoice fields object)")
    })?;
    let needs_review = match object.get("needs_review") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(_) => bail!("'needs_review' must be a boolean"),
    };
    if let Some(data) = object.get("data") {
        let fields = data
            .as_object()
            .ok_or_else(|| anyhow!("result 'data' must be an object of invoice fields"))?;
        return Ok((fields, needs_review));
    }
    Ok((object, needs_review))
}

fn text_field(object: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            match value {
                Value::String(text) => {
                    let trimmed = text.trim();
                    if !trimmed.is_empty() {
                        return Some(trimmed.to_string());
                    }
                }
                Value::Number(number) => return Some(number.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn json_numberish(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64().filter(|number| number.is_finite()),
        Value::String(text) => text
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|number| number.is_finite()),
        Value::Object(object) => object
            .get("amount")
            .or_else(|| object.get("value"))
            .and_then(json_numberish),
        _ => None,
    }
}

fn number_field(
    object: &Map<String, Value>,
    keys: &[&str],
    field: &str,
    missing: &mut Vec<String>,
) -> Result<f64> {
    let mut found: Option<(&str, &Value)> = None;
    for key in keys {
        if let Some(value) = object.get(*key) {
            if !value.is_null() {
                found = Some((key, value));
                break;
            }
        }
    }
    match found {
        None => {
            missing.push(field.to_string());
            Ok(0.0)
        }
        Some((key, value)) => json_numberish(value)
            .ok_or_else(|| anyhow!("invoice field '{field}' (key '{key}') is not a number")),
    }
}

fn optional_number_field(
    object: &Map<String, Value>,
    keys: &[&str],
    field: &str,
) -> Result<Option<f64>> {
    for key in keys {
        if let Some(value) = object.get(*key) {
            if value.is_null() {
                continue;
            }
            return json_numberish(value)
                .map(Some)
                .ok_or_else(|| anyhow!("invoice field '{field}' (key '{key}') is not a number"));
        }
    }
    Ok(None)
}

fn address_from_value(value: &Value) -> Option<AddressInput> {
    match value {
        Value::String(text) => {
            let line = text.trim();
            if line.is_empty() {
                None
            } else {
                Some(AddressInput {
                    line1: Some(line.to_string()),
                    ..AddressInput::default()
                })
            }
        }
        Value::Object(object) => {
            let address = AddressInput {
                line1: text_field(
                    object,
                    &[
                        "line1",
                        "line_1",
                        "street",
                        "street_name",
                        "address_line1",
                        "addressLine1",
                        "address1",
                        "address",
                    ],
                ),
                line2: text_field(
                    object,
                    &[
                        "line2",
                        "line_2",
                        "address_line2",
                        "addressLine2",
                        "address2",
                    ],
                ),
                city: text_field(object, &["city", "town", "locality"]),
                postal_code: text_field(
                    object,
                    &[
                        "postal_code",
                        "postalCode",
                        "zip",
                        "zip_code",
                        "postcode",
                        "post_code",
                    ],
                ),
                country: text_field(object, &["country", "country_code", "countryCode"])
                    .map(|country| country.to_ascii_uppercase()),
            };
            if address.line1.is_none()
                && address.line2.is_none()
                && address.city.is_none()
                && address.postal_code.is_none()
                && address.country.is_none()
            {
                None
            } else {
                Some(address)
            }
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_party(
    object: &Map<String, Value>,
    object_keys: &[&str],
    flat_name_keys: &[&str],
    object_name_keys: &[&str],
    flat_vat_keys: &[&str],
    flat_address_keys: &[&str],
    missing: &mut Vec<String>,
    missing_label: &str,
) -> PartyInput {
    let mut name: Option<String> = None;
    let mut vat_id: Option<String> = None;
    let mut address: Option<AddressInput> = None;

    for key in object_keys {
        if let Some(value) = object.get(*key) {
            match value {
                Value::Object(party) => {
                    name = text_field(party, object_name_keys);
                    vat_id = text_field(party, PARTY_VAT_KEYS);
                    address = PARTY_ADDRESS_KEYS
                        .iter()
                        .find_map(|key| party.get(*key).and_then(address_from_value));
                    break;
                }
                Value::String(text) if !text.trim().is_empty() => {
                    name = Some(text.trim().to_string());
                    break;
                }
                _ => {}
            }
        }
    }

    if name.is_none() {
        name = text_field(object, flat_name_keys);
    }
    if vat_id.is_none() {
        vat_id = text_field(object, flat_vat_keys);
    }
    if address.is_none() {
        address = flat_address_keys
            .iter()
            .find_map(|key| object.get(*key).and_then(address_from_value));
    }
    if name.is_none() {
        missing.push(format!("{missing_label}.name"));
    }
    PartyInput {
        name: name.unwrap_or_default(),
        vat_id,
        address,
    }
}

fn parse_lines(
    object: &Map<String, Value>,
    missing: &mut Vec<String>,
    warnings: &mut Vec<String>,
) -> Result<Vec<ExportLine>> {
    let lines_value = object
        .get("lines")
        .or_else(|| object.get("items"))
        .or_else(|| object.get("line_items"));
    let mut lines = Vec::new();
    match lines_value {
        None | Some(Value::Null) => missing.push("lines".to_string()),
        Some(Value::Array(items)) => {
            if items.is_empty() {
                missing.push("lines".to_string());
            }
            for (index, item) in items.iter().enumerate() {
                let item_object = item
                    .as_object()
                    .ok_or_else(|| anyhow!("invoice line {} must be a JSON object", index + 1))?;
                let description = text_field(
                    item_object,
                    &["description", "name", "item", "item_name", "title"],
                )
                .unwrap_or_else(|| {
                    missing.push(format!("lines[{index}].description"));
                    String::new()
                });
                let quantity = number_field(
                    item_object,
                    &["quantity", "qty"],
                    &format!("lines[{index}].quantity"),
                    missing,
                )?;
                let unit_price = number_field(
                    item_object,
                    &["unit_price", "unitPrice", "price", "rate", "net_price"],
                    &format!("lines[{index}].unit_price"),
                    missing,
                )?;
                let amount = optional_number_field(
                    item_object,
                    &["amount", "line_total", "line_amount", "total", "net_amount"],
                    &format!("lines[{index}].amount"),
                )?;
                let unit_code = text_field(
                    item_object,
                    &["unit_code", "unitCode", "unit", "uom", "unit_of_measure"],
                )
                .unwrap_or_else(|| {
                    warnings.push(format!(
                        "line {} has no unit code; using 'C62' (piece)",
                        index + 1
                    ));
                    "C62".to_string()
                });
                let amount = amount.unwrap_or_else(|| round_money(quantity * unit_price));
                lines.push(ExportLine {
                    description,
                    quantity,
                    unit_code,
                    unit_price,
                    amount,
                });
            }
        }
        Some(_) => bail!("invoice field 'lines' must be an array of line objects"),
    }
    Ok(lines)
}

fn parse_invoice_input(
    object: &Map<String, Value>,
    warnings: &mut Vec<String>,
) -> Result<InvoiceInput> {
    let mut missing: Vec<String> = Vec::new();

    let invoice_number = text_field(
        object,
        &["invoice_number", "invoice_id", "invoice_no", "number", "id"],
    )
    .unwrap_or_else(|| {
        missing.push("invoice_number".to_string());
        String::new()
    });
    let invoice_date =
        text_field(object, &["invoice_date", "date", "issue_date"]).unwrap_or_else(|| {
            missing.push("invoice_date".to_string());
            String::new()
        });
    let due_date = text_field(object, &["due_date", "payment_due_date", "dueDate"]);
    let currency = text_field(
        object,
        &[
            "currency",
            "currency_code",
            "currencyCode",
            "document_currency_code",
        ],
    )
    .unwrap_or_else(|| {
        missing.push("currency".to_string());
        String::new()
    })
    .to_ascii_uppercase();

    let seller = parse_party(
        object,
        SELLER_OBJECT_KEYS,
        SELLER_FLAT_NAME_KEYS,
        SELLER_OBJECT_NAME_KEYS,
        SELLER_FLAT_VAT_KEYS,
        SELLER_FLAT_ADDRESS_KEYS,
        &mut missing,
        "seller",
    );
    let buyer = parse_party(
        object,
        BUYER_OBJECT_KEYS,
        BUYER_FLAT_NAME_KEYS,
        BUYER_OBJECT_NAME_KEYS,
        BUYER_FLAT_VAT_KEYS,
        BUYER_FLAT_ADDRESS_KEYS,
        &mut missing,
        "buyer",
    );

    let subtotal = number_field(
        object,
        &[
            "subtotal",
            "sub_total",
            "net_amount",
            "net_total",
            "line_extension_amount",
        ],
        "subtotal",
        &mut missing,
    )?;
    let tax = number_field(
        object,
        &["tax", "tax_amount", "total_tax", "vat_amount", "vat"],
        "tax",
        &mut missing,
    )?;
    let total = number_field(
        object,
        &[
            "total",
            "total_amount",
            "grand_total",
            "gross_amount",
            "invoice_total",
            "amount",
        ],
        "total",
        &mut missing,
    )?;

    let lines = parse_lines(object, &mut missing, warnings)?;

    let provided_rate = optional_number_field(
        object,
        &["tax_rate", "vat_rate", "tax_percent", "vat_percent"],
        "tax_rate",
    )?;
    let provided_category = text_field(object, &["tax_category", "vat_category", "taxCategory"])
        .map(|category| category.to_ascii_uppercase());
    if let Some(category) = &provided_category {
        if category.len() != 1 || !category.bytes().all(|byte| byte.is_ascii_uppercase()) {
            bail!(
                "tax_category '{category}' must be a single uppercase letter category code (e.g. S, Z, E)"
            );
        }
    }

    if !missing.is_empty() {
        bail!(
            "result is missing required invoice field(s): {}",
            missing.join(", ")
        );
    }

    let (tax_rate, derived_rate) = match provided_rate {
        Some(rate) => {
            if !rate.is_finite() || rate < 0.0 {
                bail!("tax_rate must be a non-negative number");
            }
            (rate, false)
        }
        None => {
            let rate = if subtotal.abs() < 1e-9 {
                if tax.abs() > 1e-9 {
                    warnings.push(
                        "tax_rate not provided and subtotal is zero; using 0% VAT rate although tax is non-zero"
                            .to_string(),
                    );
                }
                0.0
            } else {
                round_money(tax / subtotal * 100.0)
            };
            if !rate.is_finite() {
                bail!("could not derive a finite VAT rate from tax/subtotal; provide tax_rate");
            }
            (rate, true)
        }
    };
    if derived_rate {
        warnings.push(format!(
            "tax_rate not provided; deriving an effective VAT rate of {:.2}% from tax/subtotal",
            tax_rate
        ));
    }
    let tax_category = provided_category.unwrap_or_else(|| {
        warnings.push("tax_category not provided; using 'S' (standard rate)".to_string());
        "S".to_string()
    });

    let iban = text_field(object, &["iban", "iban_id", "bank_account_iban"]);
    let payment_reference = text_field(
        object,
        &[
            "payment_reference",
            "paymentReference",
            "payment_id",
            "reference",
        ],
    );

    Ok(InvoiceInput {
        invoice_number,
        invoice_date,
        due_date,
        currency,
        seller,
        buyer,
        subtotal,
        tax,
        total,
        tax_rate,
        tax_category,
        lines,
        iban,
        payment_reference,
    })
}

fn validate_export_input(input: &InvoiceInput) -> Result<()> {
    if !is_iso_date(&input.invoice_date) {
        bail!(
            "invoice_date '{}' is not an ISO date (YYYY-MM-DD)",
            input.invoice_date
        );
    }
    if let Some(due_date) = &input.due_date {
        if !is_iso_date(due_date) {
            bail!("due_date '{due_date}' is not an ISO date (YYYY-MM-DD)");
        }
    }
    if !is_currency_code(&input.currency) {
        bail!(
            "currency '{}' is not a three-letter uppercase ISO 4217 code",
            input.currency
        );
    }
    Ok(())
}

fn push_export_warnings(input: &InvoiceInput, warnings: &mut Vec<String>) {
    if input.seller.vat_id.is_none() {
        warnings.push("seller VAT ID is missing; many e-invoicing profiles require it".to_string());
    }
    if input.buyer.vat_id.is_none() {
        warnings.push("buyer VAT ID is missing; many e-invoicing profiles require it".to_string());
    }
    for (label, party) in [("seller", &input.seller), ("buyer", &input.buyer)] {
        match &party.address {
            None => warnings.push(format!(
                "{label} address is missing; official XRechnung/Peppol/Factur-X validators may reject the document"
            )),
            Some(address) => {
                match &address.country {
                    None => warnings.push(format!(
                        "{label} address has no country code; official profile validators may reject the document"
                    )),
                    Some(country)
                        if country.len() != 2
                            || !country.bytes().all(|byte| byte.is_ascii_uppercase()) =>
                    {
                        warnings.push(format!(
                            "{label} country code '{country}' is not a two-letter uppercase ISO code"
                        ));
                    }
                    _ => {}
                }
                if address.line1.is_none() {
                    warnings.push(format!("{label} address has no street/address line"));
                }
            }
        }
    }
    if let Some(vat) = &input.seller.vat_id {
        if !looks_like_vat(vat) {
            warnings.push(format!(
                "seller VAT ID '{vat}' does not match the basic two-letter-prefix VAT format"
            ));
        }
    }
    if let Some(vat) = &input.buyer.vat_id {
        if !looks_like_vat(vat) {
            warnings.push(format!(
                "buyer VAT ID '{vat}' does not match the basic two-letter-prefix VAT format"
            ));
        }
    }
    if input.iban.is_none() {
        warnings
            .push("iban is missing; payment means are omitted from the generated XML".to_string());
    }
}

// ---------------------------------------------------------------------------
// Export: XML generation
// ---------------------------------------------------------------------------

fn xml_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn format_attributes(attrs: &[(&str, &str)]) -> String {
    let mut rendered = String::new();
    for (key, value) in attrs {
        rendered.push(' ');
        rendered.push_str(key);
        rendered.push_str("=\"");
        rendered.push_str(&xml_escape(value));
        rendered.push('"');
    }
    rendered
}

struct XmlWriter {
    output: String,
    depth: usize,
}

impl XmlWriter {
    fn new() -> Self {
        Self {
            output: String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"),
            depth: 0,
        }
    }

    fn line(&mut self, text: &str) {
        for _ in 0..self.depth {
            self.output.push_str("  ");
        }
        self.output.push_str(text);
        self.output.push('\n');
    }

    fn start(&mut self, tag: &str, attrs: &[(&str, &str)]) {
        self.line(&format!("<{tag}{}>", format_attributes(attrs)));
        self.depth += 1;
    }

    fn empty(&mut self, tag: &str, attrs: &[(&str, &str)]) {
        self.line(&format!("<{tag}{}/>", format_attributes(attrs)));
    }

    fn close(&mut self, tag: &str) {
        if self.depth == 0 {
            debug_assert!(false, "unbalanced XML close for {tag}");
            return;
        }
        self.depth -= 1;
        self.line(&format!("</{tag}>"));
    }

    fn text(&mut self, tag: &str, attrs: &[(&str, &str)], value: &str) {
        self.line(&format!(
            "<{tag}{}>{}</{tag}>",
            format_attributes(attrs),
            xml_escape(value)
        ));
    }

    fn finish(self) -> String {
        self.output
    }
}

fn round_money(value: f64) -> f64 {
    let rounded = (value * 100.0).round() / 100.0;
    if rounded == 0.0 {
        0.0
    } else {
        rounded
    }
}

fn format_money(value: f64) -> String {
    let normalized = if value.abs() < 0.000_000_5 {
        0.0
    } else {
        value
    };
    format!("{normalized:.2}")
}

fn format_quantity(value: f64) -> String {
    let rounded = (value * 10_000.0).round() / 10_000.0;
    if rounded == 0.0 {
        "0".to_string()
    } else {
        format!("{rounded}")
    }
}

fn iso_date_to_102(date: &str) -> String {
    date.chars().filter(|character| *character != '-').collect()
}

fn write_ubl_party(writer: &mut XmlWriter, container: &str, party: &PartyInput) {
    writer.start(container, &[]);
    writer.start("cac:Party", &[]);
    writer.start("cac:PartyName", &[]);
    writer.text("cbc:Name", &[], &party.name);
    writer.close("cac:PartyName");
    if let Some(address) = &party.address {
        writer.start("cac:PostalAddress", &[]);
        if let Some(line1) = &address.line1 {
            writer.text("cbc:StreetName", &[], line1);
        }
        if let Some(line2) = &address.line2 {
            writer.text("cbc:AdditionalStreetAddressLine", &[], line2);
        }
        if let Some(city) = &address.city {
            writer.text("cbc:CityName", &[], city);
        }
        if let Some(postal_code) = &address.postal_code {
            writer.text("cbc:PostalZone", &[], postal_code);
        }
        if let Some(country) = &address.country {
            writer.start("cac:Country", &[]);
            writer.text("cbc:IdentificationCode", &[], country);
            writer.close("cac:Country");
        }
        writer.close("cac:PostalAddress");
    }
    if let Some(vat_id) = &party.vat_id {
        writer.start("cac:PartyTaxScheme", &[]);
        writer.text("cbc:CompanyID", &[], vat_id);
        writer.start("cac:TaxScheme", &[]);
        writer.text("cbc:ID", &[], "VAT");
        writer.close("cac:TaxScheme");
        writer.close("cac:PartyTaxScheme");
    }
    writer.start("cac:PartyLegalEntity", &[]);
    writer.text("cbc:RegistrationName", &[], &party.name);
    writer.close("cac:PartyLegalEntity");
    writer.close("cac:Party");
    writer.close(container);
}

fn write_cii_party(writer: &mut XmlWriter, container: &str, party: &PartyInput) {
    writer.start(container, &[]);
    writer.text("ram:Name", &[], &party.name);
    if let Some(address) = &party.address {
        writer.start("ram:PostalTradeAddress", &[]);
        if let Some(line1) = &address.line1 {
            writer.text("ram:LineOne", &[], line1);
        }
        if let Some(line2) = &address.line2 {
            writer.text("ram:LineTwo", &[], line2);
        }
        if let Some(city) = &address.city {
            writer.text("ram:CityName", &[], city);
        }
        if let Some(postal_code) = &address.postal_code {
            writer.text("ram:PostcodeCode", &[], postal_code);
        }
        if let Some(country) = &address.country {
            writer.text("ram:CountryID", &[], country);
        }
        writer.close("ram:PostalTradeAddress");
    }
    if let Some(vat_id) = &party.vat_id {
        writer.start("ram:SpecifiedTaxRegistration", &[]);
        writer.text("ram:ID", &[("schemeID", "VA")], vat_id);
        writer.close("ram:SpecifiedTaxRegistration");
    }
    writer.close(container);
}

fn build_ubl_xml(input: &InvoiceInput, format: EinvoiceExportFormat) -> String {
    let currency = input.currency.as_str();
    let mut writer = XmlWriter::new();
    writer.start(
        "Invoice",
        &[
            ("xmlns", UBL_INVOICE_NS),
            ("xmlns:cac", UBL_CAC_NS),
            ("xmlns:cbc", UBL_CBC_NS),
        ],
    );

    match format {
        EinvoiceExportFormat::XrechnungUbl => {
            writer.text("cbc:CustomizationID", &[], XRECHNUNG_CUSTOMIZATION_ID);
        }
        EinvoiceExportFormat::PeppolBis => {
            writer.text("cbc:CustomizationID", &[], PEPPOL_CUSTOMIZATION_ID);
            writer.text("cbc:ProfileID", &[], PEPPOL_PROFILE_ID);
        }
        _ => {}
    }

    writer.text("cbc:ID", &[], &input.invoice_number);
    writer.text("cbc:IssueDate", &[], &input.invoice_date);
    if let Some(due_date) = &input.due_date {
        writer.text("cbc:DueDate", &[], due_date);
    }
    writer.text("cbc:InvoiceTypeCode", &[], "380");
    writer.text("cbc:DocumentCurrencyCode", &[], currency);
    write_ubl_party(&mut writer, "cac:AccountingSupplierParty", &input.seller);
    write_ubl_party(&mut writer, "cac:AccountingCustomerParty", &input.buyer);

    if input.iban.is_some() || input.payment_reference.is_some() {
        writer.start("cac:PaymentMeans", &[]);
        writer.text("cbc:PaymentMeansCode", &[], "30");
        if let Some(reference) = &input.payment_reference {
            writer.text("cbc:PaymentID", &[], reference);
        }
        if let Some(iban) = &input.iban {
            writer.start("cac:PayeeFinancialAccount", &[]);
            writer.text("cbc:ID", &[], iban);
            writer.close("cac:PayeeFinancialAccount");
        }
        writer.close("cac:PaymentMeans");
    }

    writer.start("cac:TaxTotal", &[]);
    writer.text(
        "cbc:TaxAmount",
        &[("currencyID", currency)],
        &format_money(input.tax),
    );
    writer.start("cac:TaxSubtotal", &[]);
    writer.text(
        "cbc:TaxableAmount",
        &[("currencyID", currency)],
        &format_money(input.subtotal),
    );
    writer.text(
        "cbc:TaxAmount",
        &[("currencyID", currency)],
        &format_money(input.tax),
    );
    writer.start("cac:TaxCategory", &[]);
    writer.text("cbc:ID", &[], &input.tax_category);
    writer.text("cbc:Percent", &[], &format_money(input.tax_rate));
    writer.start("cac:TaxScheme", &[]);
    writer.text("cbc:ID", &[], "VAT");
    writer.close("cac:TaxScheme");
    writer.close("cac:TaxCategory");
    writer.close("cac:TaxSubtotal");
    writer.close("cac:TaxTotal");

    writer.start("cac:LegalMonetaryTotal", &[]);
    writer.text(
        "cbc:LineExtensionAmount",
        &[("currencyID", currency)],
        &format_money(input.subtotal),
    );
    writer.text(
        "cbc:TaxExclusiveAmount",
        &[("currencyID", currency)],
        &format_money(input.subtotal),
    );
    writer.text(
        "cbc:TaxInclusiveAmount",
        &[("currencyID", currency)],
        &format_money(input.total),
    );
    writer.text(
        "cbc:PayableAmount",
        &[("currencyID", currency)],
        &format_money(input.total),
    );
    writer.close("cac:LegalMonetaryTotal");

    for (index, line) in input.lines.iter().enumerate() {
        writer.start("cac:InvoiceLine", &[]);
        writer.text("cbc:ID", &[], &(index + 1).to_string());
        writer.text(
            "cbc:InvoicedQuantity",
            &[("unitCode", line.unit_code.as_str())],
            &format_quantity(line.quantity),
        );
        writer.text(
            "cbc:LineExtensionAmount",
            &[("currencyID", currency)],
            &format_money(line.amount),
        );
        writer.start("cac:Item", &[]);
        writer.text("cbc:Name", &[], &line.description);
        writer.start("cac:ClassifiedTaxCategory", &[]);
        writer.text("cbc:ID", &[], &input.tax_category);
        writer.text("cbc:Percent", &[], &format_money(input.tax_rate));
        writer.start("cac:TaxScheme", &[]);
        writer.text("cbc:ID", &[], "VAT");
        writer.close("cac:TaxScheme");
        writer.close("cac:ClassifiedTaxCategory");
        writer.close("cac:Item");
        writer.start("cac:Price", &[]);
        writer.text(
            "cbc:PriceAmount",
            &[("currencyID", currency)],
            &format_money(line.unit_price),
        );
        writer.close("cac:Price");
        writer.close("cac:InvoiceLine");
    }

    writer.close("Invoice");
    writer.finish()
}

fn build_cii_xml(input: &InvoiceInput, format: EinvoiceExportFormat) -> String {
    let currency = input.currency.as_str();
    let mut writer = XmlWriter::new();
    writer.start(
        "rsm:CrossIndustryInvoice",
        &[
            ("xmlns:rsm", CII_RSM_NS),
            ("xmlns:ram", CII_RAM_NS),
            ("xmlns:udt", CII_UDT_NS),
        ],
    );

    if format == EinvoiceExportFormat::FacturX {
        writer.start("rsm:ExchangedDocumentContext", &[]);
        writer.start("ram:GuidelineSpecifiedDocumentContextParameter", &[]);
        writer.text("ram:ID", &[], FACTURX_GUIDELINE_ID);
        writer.close("ram:GuidelineSpecifiedDocumentContextParameter");
        writer.close("rsm:ExchangedDocumentContext");
    }

    writer.start("rsm:ExchangedDocument", &[]);
    writer.text("ram:ID", &[], &input.invoice_number);
    writer.text("ram:TypeCode", &[], "380");
    writer.start("ram:IssueDateTime", &[]);
    writer.text(
        "udt:DateTimeString",
        &[("format", "102")],
        &iso_date_to_102(&input.invoice_date),
    );
    writer.close("ram:IssueDateTime");
    writer.close("rsm:ExchangedDocument");

    writer.start("rsm:SupplyChainTradeTransaction", &[]);
    for (index, line) in input.lines.iter().enumerate() {
        writer.start("ram:IncludedSupplyChainTradeLineItem", &[]);
        writer.start("ram:AssociatedDocumentLineDocument", &[]);
        writer.text("ram:LineID", &[], &(index + 1).to_string());
        writer.close("ram:AssociatedDocumentLineDocument");
        writer.start("ram:SpecifiedTradeProduct", &[]);
        writer.text("ram:Name", &[], &line.description);
        writer.close("ram:SpecifiedTradeProduct");
        writer.start("ram:SpecifiedLineTradeAgreement", &[]);
        writer.start("ram:NetPriceProductTradePrice", &[]);
        writer.text("ram:ChargeAmount", &[], &format_money(line.unit_price));
        writer.close("ram:NetPriceProductTradePrice");
        writer.close("ram:SpecifiedLineTradeAgreement");
        writer.start("ram:SpecifiedLineTradeDelivery", &[]);
        writer.text(
            "ram:BilledQuantity",
            &[("unitCode", line.unit_code.as_str())],
            &format_quantity(line.quantity),
        );
        writer.close("ram:SpecifiedLineTradeDelivery");
        writer.start("ram:SpecifiedLineTradeSettlement", &[]);
        writer.start("ram:ApplicableTradeTax", &[]);
        writer.text("ram:TypeCode", &[], "VAT");
        writer.text("ram:CategoryCode", &[], &input.tax_category);
        writer.text(
            "ram:RateApplicablePercent",
            &[],
            &format_money(input.tax_rate),
        );
        writer.close("ram:ApplicableTradeTax");
        writer.start("ram:SpecifiedTradeSettlementLineMonetarySummation", &[]);
        writer.text("ram:LineTotalAmount", &[], &format_money(line.amount));
        writer.close("ram:SpecifiedTradeSettlementLineMonetarySummation");
        writer.close("ram:SpecifiedLineTradeSettlement");
        writer.close("ram:IncludedSupplyChainTradeLineItem");
    }

    writer.start("ram:ApplicableHeaderTradeAgreement", &[]);
    write_cii_party(&mut writer, "ram:SellerTradeParty", &input.seller);
    write_cii_party(&mut writer, "ram:BuyerTradeParty", &input.buyer);
    writer.close("ram:ApplicableHeaderTradeAgreement");
    writer.empty("ram:ApplicableHeaderTradeDelivery", &[]);

    writer.start("ram:ApplicableHeaderTradeSettlement", &[]);
    if let Some(reference) = &input.payment_reference {
        writer.text("ram:PaymentReference", &[], reference);
    }
    writer.text("ram:InvoiceCurrencyCode", &[], currency);
    if let Some(iban) = &input.iban {
        writer.start("ram:SpecifiedTradeSettlementPaymentMeans", &[]);
        writer.text("ram:TypeCode", &[], "58");
        writer.start("ram:PayeePartyCreditorFinancialAccount", &[]);
        writer.text("ram:IBANID", &[], iban);
        writer.close("ram:PayeePartyCreditorFinancialAccount");
        writer.close("ram:SpecifiedTradeSettlementPaymentMeans");
    }
    writer.start("ram:ApplicableTradeTax", &[]);
    writer.text("ram:CalculatedAmount", &[], &format_money(input.tax));
    writer.text("ram:TypeCode", &[], "VAT");
    writer.text("ram:BasisAmount", &[], &format_money(input.subtotal));
    writer.text("ram:CategoryCode", &[], &input.tax_category);
    writer.text(
        "ram:RateApplicablePercent",
        &[],
        &format_money(input.tax_rate),
    );
    writer.close("ram:ApplicableTradeTax");

    if let Some(due_date) = &input.due_date {
        writer.start("ram:SpecifiedTradePaymentTerms", &[]);
        writer.start("ram:DueDateDateTime", &[]);
        writer.text(
            "udt:DateTimeString",
            &[("format", "102")],
            &iso_date_to_102(due_date),
        );
        writer.close("ram:DueDateDateTime");
        writer.close("ram:SpecifiedTradePaymentTerms");
    }

    writer.start("ram:SpecifiedTradeSettlementHeaderMonetarySummation", &[]);
    writer.text("ram:LineTotalAmount", &[], &format_money(input.subtotal));
    writer.text(
        "ram:TaxBasisTotalAmount",
        &[],
        &format_money(input.subtotal),
    );
    writer.text(
        "ram:TaxTotalAmount",
        &[("currencyID", currency)],
        &format_money(input.tax),
    );
    writer.text("ram:GrandTotalAmount", &[], &format_money(input.total));
    writer.text("ram:DuePayableAmount", &[], &format_money(input.total));
    writer.close("ram:SpecifiedTradeSettlementHeaderMonetarySummation");
    writer.close("ram:ApplicableHeaderTradeSettlement");
    writer.close("rsm:SupplyChainTradeTransaction");
    writer.close("rsm:CrossIndustryInvoice");
    writer.finish()
}

fn generate_invoice_export(
    value: &Value,
    format: EinvoiceExportFormat,
    force: bool,
) -> Result<GeneratedInvoice> {
    let (fields_object, needs_review) = result_fields_and_review(value)?;
    let mut warnings = Vec::new();
    if needs_review {
        if !force {
            bail!("refusing to export a result marked needs_review without --force");
        }
        warnings.push(
            "result is marked needs_review; exporting because --force was supplied".to_string(),
        );
    }

    let input = parse_invoice_input(fields_object, &mut warnings)?;
    validate_export_input(&input)?;
    push_export_warnings(&input, &mut warnings);

    let xml = match format {
        EinvoiceExportFormat::XrechnungUbl
        | EinvoiceExportFormat::PeppolBis
        | EinvoiceExportFormat::Ubl => build_ubl_xml(&input, format),
        EinvoiceExportFormat::Cii | EinvoiceExportFormat::FacturX => build_cii_xml(&input, format),
    };

    let check = validate_invoice_xml(&xml, format.validate_target(), "generated XML");
    for issue in &check.errors {
        warnings.push(format!(
            "generated XML check reported {}: {}",
            issue.code, issue.message
        ));
    }

    if format == EinvoiceExportFormat::FacturX {
        warnings.push(
            "Factur-X export is CII XML only; no PDF/A-3 container or embedded XML attachment is produced"
                .to_string(),
        );
    }
    warnings.push(EXPORT_DISCLAIMER.to_string());

    Ok(GeneratedInvoice {
        format,
        invoice_number: input.invoice_number,
        xml,
        warnings,
    })
}

fn export_report_json(generated: &GeneratedInvoice, output: &Path, applied: bool) -> Value {
    json!({
        "format": generated.format.as_str(),
        "output": output.display().to_string(),
        "invoice_number": generated.invoice_number,
        "bytes": generated.xml.len(),
        "warnings": generated.warnings,
        "applied": applied,
    })
}

fn read_result_json(path: &Path) -> Result<Value> {
    if path == Path::new("-") {
        let text = read_stdin_string()?;
        serde_json::from_str(&text).context("parse result JSON from stdin")
    } else {
        let label = path.display().to_string();
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read result JSON {label}"))?;
        serde_json::from_str(&text).with_context(|| format!("parse result JSON {label}"))
    }
}

fn run_export_command(args: &EinvoiceExportArgs, ctx: &Context) -> Result<()> {
    let value = read_result_json(&args.result)?;
    let mut generated = generate_invoice_export(&value, args.format, args.force)?;

    let mut applied = false;
    if args.apply {
        if ctx.dry_run {
            generated.warnings.push(
                "dry run: --apply was requested but the output file was not written".to_string(),
            );
        } else {
            check_output(&args.output, args.overwrite)
                .with_context(|| format!("check output {}", args.output.display()))?;
            write_atomic(&args.output, generated.xml.as_bytes())
                .with_context(|| format!("write {}", args.output.display()))?;
            applied = true;
        }
    }

    let report = export_report_json(&generated, &args.output, applied);
    if ctx.json {
        emit_json(&report, true, &generated.warnings, &[]);
    } else if applied {
        println!(
            "wrote {} e-invoice XML for {} to {} ({} bytes)",
            generated.format.as_str(),
            generated.invoice_number,
            args.output.display(),
            generated.xml.len()
        );
        for warning in &generated.warnings {
            eprintln!("warning: {warning}");
        }
    } else {
        print!("{}", generated.xml);
        eprintln!(
            "preview only: no file written; pass --apply to write {}",
            args.output.display()
        );
        for warning in &generated.warnings {
            eprintln!("warning: {warning}");
        }
    }
    Ok(())
}

// Tests are appended below.

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{test_ctx, tmpdir};
    use serde_json::{json, Value};
    use std::fs;
    use std::path::Path;

    fn ubl_xrechnung_xml() -> String {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<Invoice xmlns="urn:oasis:names:specification:ubl:schema:xsd:Invoice-2" xmlns:cac="urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2" xmlns:cbc="urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2">
  <cbc:CustomizationID>urn:cen.eu:en16931:2017#compliant#urn:xeinkauf.de:kosit:xrechnung_3.0</cbc:CustomizationID>
  <cbc:ID>INV-2024-001</cbc:ID>
  <cbc:IssueDate>2024-05-01</cbc:IssueDate>
  <cbc:DueDate>2024-05-31</cbc:DueDate>
  <cbc:DocumentCurrencyCode>EUR</cbc:DocumentCurrencyCode>
  <cac:AccountingSupplierParty><cac:Party>
    <cac:PartyName><cbc:Name>Seller GmbH</cbc:Name></cac:PartyName>
    <cac:PostalAddress><cbc:StreetName>Hauptstr. 1</cbc:StreetName><cbc:CityName>Berlin</cbc:CityName><cbc:PostalZone>10115</cbc:PostalZone><cac:Country><cbc:IdentificationCode>DE</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
    <cac:PartyTaxScheme><cbc:CompanyID>DE123456789</cbc:CompanyID></cac:PartyTaxScheme>
  </cac:Party></cac:AccountingSupplierParty>
  <cac:AccountingCustomerParty><cac:Party>
    <cac:PartyName><cbc:Name>Buyer AG</cbc:Name></cac:PartyName>
    <cac:PostalAddress><cbc:StreetName>Rue de Rivoli 1</cbc:StreetName><cbc:CityName>Paris</cbc:CityName><cbc:PostalZone>75001</cbc:PostalZone><cac:Country><cbc:IdentificationCode>FR</cbc:IdentificationCode></cac:Country></cac:PostalAddress>
    <cac:PartyTaxScheme><cbc:CompanyID>FR12345678901</cbc:CompanyID></cac:PartyTaxScheme>
  </cac:Party></cac:AccountingCustomerParty>
  <cac:PaymentMeans><cbc:PaymentID>REF-1</cbc:PaymentID><cac:PayeeFinancialAccount><cbc:ID>DE89370400440532013000</cbc:ID></cac:PayeeFinancialAccount></cac:PaymentMeans>
  <cac:TaxTotal><cbc:TaxAmount currencyID="EUR">19.00</cbc:TaxAmount></cac:TaxTotal>
  <cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID="EUR">100.00</cbc:LineExtensionAmount><cbc:TaxInclusiveAmount currencyID="EUR">119.00</cbc:TaxInclusiveAmount></cac:LegalMonetaryTotal>
  <cac:InvoiceLine>
    <cbc:ID>1</cbc:ID>
    <cbc:InvoicedQuantity unitCode="C62">2</cbc:InvoicedQuantity>
    <cbc:LineExtensionAmount currencyID="EUR">100.00</cbc:LineExtensionAmount>
    <cac:Item><cbc:Name>Widget</cbc:Name></cac:Item>
    <cac:Price><cbc:PriceAmount currencyID="EUR">50.00</cbc:PriceAmount></cac:Price>
  </cac:InvoiceLine>
</Invoice>
"#
        .to_string()
    }

    fn cii_facturx_xml() -> String {
        r#"<?xml version="1.0" encoding="UTF-8"?>
<rsm:CrossIndustryInvoice xmlns:rsm="urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100" xmlns:ram="urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100" xmlns:udt="urn:un:unece:uncefact:data:standard:UnqualifiedDataType:100">
  <rsm:ExchangedDocumentContext>
    <ram:GuidelineSpecifiedDocumentContextParameter>
      <ram:ID>urn:cen.eu:en16931:2017#compliant#urn:factur-x.eu:1p0:basic</ram:ID>
    </ram:GuidelineSpecifiedDocumentContextParameter>
  </rsm:ExchangedDocumentContext>
  <rsm:ExchangedDocument>
    <ram:ID>CII-2024-001</ram:ID>
    <ram:TypeCode>380</ram:TypeCode>
    <ram:IssueDateTime><udt:DateTimeString format="102">20240520</udt:DateTimeString></ram:IssueDateTime>
  </rsm:ExchangedDocument>
  <rsm:SupplyChainTradeTransaction>
    <ram:IncludedSupplyChainTradeLineItem>
      <ram:AssociatedDocumentLineDocument><ram:LineID>1</ram:LineID></ram:AssociatedDocumentLineDocument>
      <ram:SpecifiedTradeProduct><ram:Name>Widget</ram:Name></ram:SpecifiedTradeProduct>
      <ram:SpecifiedLineTradeAgreement><ram:NetPriceProductTradePrice><ram:ChargeAmount>10.00</ram:ChargeAmount></ram:NetPriceProductTradePrice></ram:SpecifiedLineTradeAgreement>
      <ram:SpecifiedLineTradeDelivery><ram:BilledQuantity unitCode="C62">2</ram:BilledQuantity></ram:SpecifiedLineTradeDelivery>
      <ram:SpecifiedLineTradeSettlement>
        <ram:ApplicableTradeTax><ram:TypeCode>VAT</ram:TypeCode><ram:CategoryCode>S</ram:CategoryCode><ram:RateApplicablePercent>19.00</ram:RateApplicablePercent></ram:ApplicableTradeTax>
        <ram:SpecifiedTradeSettlementLineMonetarySummation><ram:LineTotalAmount>20.00</ram:LineTotalAmount></ram:SpecifiedTradeSettlementLineMonetarySummation>
      </ram:SpecifiedLineTradeSettlement>
    </ram:IncludedSupplyChainTradeLineItem>
    <ram:ApplicableHeaderTradeAgreement>
      <ram:SellerTradeParty>
        <ram:Name>Seller GmbH</ram:Name>
        <ram:PostalTradeAddress><ram:LineOne>Hauptstr. 1</ram:LineOne><ram:CityName>Berlin</ram:CityName><ram:PostcodeCode>10115</ram:PostcodeCode><ram:CountryID>DE</ram:CountryID></ram:PostalTradeAddress>
        <ram:SpecifiedTaxRegistration><ram:ID schemeID="VA">DE123456789</ram:ID></ram:SpecifiedTaxRegistration>
      </ram:SellerTradeParty>
      <ram:BuyerTradeParty>
        <ram:Name>Buyer AG</ram:Name>
        <ram:PostalTradeAddress><ram:LineOne>Rue de Rivoli 1</ram:LineOne><ram:CityName>Paris</ram:CityName><ram:PostcodeCode>75001</ram:PostcodeCode><ram:CountryID>FR</ram:CountryID></ram:PostalTradeAddress>
        <ram:SpecifiedTaxRegistration><ram:ID schemeID="VA">FR12345678901</ram:ID></ram:SpecifiedTaxRegistration>
      </ram:BuyerTradeParty>
    </ram:ApplicableHeaderTradeAgreement>
    <ram:ApplicableHeaderTradeDelivery/>
    <ram:ApplicableHeaderTradeSettlement>
      <ram:InvoiceCurrencyCode>EUR</ram:InvoiceCurrencyCode>
      <ram:SpecifiedTradeSettlementPaymentMeans>
        <ram:PayeePartyCreditorFinancialAccount><ram:IBANID>DE89370400440532013000</ram:IBANID></ram:PayeePartyCreditorFinancialAccount>
      </ram:SpecifiedTradeSettlementPaymentMeans>
      <ram:ApplicableTradeTax>
        <ram:CalculatedAmount>3.80</ram:CalculatedAmount>
        <ram:TypeCode>VAT</ram:TypeCode>
        <ram:BasisAmount>20.00</ram:BasisAmount>
        <ram:CategoryCode>S</ram:CategoryCode>
        <ram:RateApplicablePercent>19.00</ram:RateApplicablePercent>
      </ram:ApplicableTradeTax>
      <ram:SpecifiedTradePaymentTerms>
        <ram:DueDateDateTime><udt:DateTimeString format="102">20240620</udt:DateTimeString></ram:DueDateDateTime>
      </ram:SpecifiedTradePaymentTerms>
      <ram:SpecifiedTradeSettlementHeaderMonetarySummation>
        <ram:LineTotalAmount>20.00</ram:LineTotalAmount>
        <ram:TaxBasisTotalAmount>20.00</ram:TaxBasisTotalAmount>
        <ram:TaxTotalAmount currencyID="EUR">3.80</ram:TaxTotalAmount>
        <ram:GrandTotalAmount>23.80</ram:GrandTotalAmount>
        <ram:DuePayableAmount>23.80</ram:DuePayableAmount>
      </ram:SpecifiedTradeSettlementHeaderMonetarySummation>
    </ram:ApplicableHeaderTradeSettlement>
  </rsm:SupplyChainTradeTransaction>
</rsm:CrossIndustryInvoice>
"#
        .to_string()
    }

    fn invoice_json() -> Value {
        json!({
            "invoice_number": "INV-2024-001",
            "invoice_date": "2024-05-01",
            "due_date": "2024-05-31",
            "currency": "EUR",
            "seller": {
                "name": "Seller GmbH",
                "vat_id": "DE123456789",
                "address": {
                    "line1": "Hauptstr. 1",
                    "city": "Berlin",
                    "postal_code": "10115",
                    "country": "DE"
                }
            },
            "buyer": {
                "name": "Buyer AG",
                "vat_id": "FR12345678901",
                "address": {
                    "line1": "Rue de Rivoli 1",
                    "city": "Paris",
                    "postal_code": "75001",
                    "country": "FR"
                }
            },
            "subtotal": 100.0,
            "tax": 19.0,
            "total": 119.0,
            "tax_rate": 19.0,
            "tax_category": "S",
            "lines": [{
                "description": "Widget",
                "quantity": 2.0,
                "unit_code": "C62",
                "unit_price": 50.0,
                "amount": 100.0
            }],
            "iban": "DE89370400440532013000",
            "payment_reference": "REF-1"
        })
    }

    fn has_error(report: &InvoiceReport, code: &str, path: Option<&str>) -> bool {
        report
            .errors
            .iter()
            .any(|error| error.code == code && error.path.as_deref() == path)
    }

    // ------------------------------------------------------------------
    // validate
    // ------------------------------------------------------------------

    #[test]
    fn validate_minimal_ubl_xrechnung_document() {
        let report = validate_invoice_xml(
            &ubl_xrechnung_xml(),
            EinvoiceValidateFormat::Auto,
            "invoice.xml",
        );
        assert!(report.valid(), "{:?}", report.errors);
        assert_eq!(report.file, "invoice.xml");
        assert_eq!(report.format, "xrechnung");
        assert_eq!(report.warnings.len(), 1, "{:?}", report.warnings);
        assert_eq!(report.warnings[0], STRUCTURAL_DISCLAIMER);

        assert_eq!(report.fields["invoice_number"], json!("INV-2024-001"));
        assert_eq!(report.fields["invoice_date"], json!("2024-05-01"));
        assert_eq!(report.fields["due_date"], json!("2024-05-31"));
        assert_eq!(report.fields["currency"], json!("EUR"));
        assert_eq!(report.fields["seller"]["name"], json!("Seller GmbH"));
        assert_eq!(report.fields["seller"]["vat_id"], json!("DE123456789"));
        assert_eq!(
            report.fields["seller"]["address"],
            json!("Hauptstr. 1, Berlin, 10115, DE")
        );
        assert_eq!(report.fields["buyer"]["name"], json!("Buyer AG"));
        assert_eq!(report.fields["buyer"]["vat_id"], json!("FR12345678901"));
        assert_eq!(
            report.fields["buyer"]["address"],
            json!("Rue de Rivoli 1, Paris, 75001, FR")
        );
        assert_eq!(report.fields["subtotal"], json!(100.0));
        assert_eq!(report.fields["tax"], json!(19.0));
        assert_eq!(report.fields["total"], json!(119.0));
        assert_eq!(report.fields["iban"], json!("DE89370400440532013000"));
        assert_eq!(report.fields["payment_reference"], json!("REF-1"));
        assert_eq!(report.fields["lines"][0]["description"], json!("Widget"));
        assert_eq!(report.fields["lines"][0]["quantity"], json!(2.0));
        assert_eq!(report.fields["lines"][0]["unit_code"], json!("C62"));
        assert_eq!(report.fields["lines"][0]["unit_price"], json!(50.0));
        assert_eq!(report.fields["lines"][0]["amount"], json!(100.0));

        let value = report.to_json();
        assert_eq!(value["valid"], json!(true));
        assert_eq!(value["errors"], json!([]));
        assert_eq!(value["fields"]["invoice_number"], json!("INV-2024-001"));
    }

    #[test]
    fn validate_minimal_cii_facturx_document() {
        let report = validate_invoice_xml(
            &cii_facturx_xml(),
            EinvoiceValidateFormat::Auto,
            "invoice.xml",
        );
        assert!(report.valid(), "{:?}", report.errors);
        assert_eq!(report.format, "factur-x");
        assert_eq!(report.warnings, vec![STRUCTURAL_DISCLAIMER.to_string()]);

        assert_eq!(report.fields["invoice_number"], json!("CII-2024-001"));
        assert_eq!(report.fields["invoice_date"], json!("2024-05-20"));
        assert_eq!(report.fields["due_date"], json!("2024-06-20"));
        assert_eq!(report.fields["currency"], json!("EUR"));
        assert_eq!(report.fields["seller"]["name"], json!("Seller GmbH"));
        assert_eq!(report.fields["seller"]["vat_id"], json!("DE123456789"));
        assert_eq!(
            report.fields["seller"]["address"],
            json!("Hauptstr. 1, Berlin, 10115, DE")
        );
        assert_eq!(report.fields["buyer"]["name"], json!("Buyer AG"));
        assert_eq!(report.fields["buyer"]["vat_id"], json!("FR12345678901"));
        assert_eq!(report.fields["subtotal"], json!(20.0));
        assert_eq!(report.fields["tax"], json!(3.8));
        assert_eq!(report.fields["total"], json!(23.8));
        assert_eq!(report.fields["iban"], json!("DE89370400440532013000"));
        assert_eq!(report.fields["lines"][0]["description"], json!("Widget"));
        assert_eq!(report.fields["lines"][0]["quantity"], json!(2.0));
        assert_eq!(report.fields["lines"][0]["unit_price"], json!(10.0));
        assert_eq!(report.fields["lines"][0]["amount"], json!(20.0));
    }

    #[test]
    fn validate_detects_plain_ubl_and_enforces_requested_profiles() {
        let plain_ubl = ubl_xrechnung_xml().replace(
            "  <cbc:CustomizationID>urn:cen.eu:en16931:2017#compliant#urn:xeinkauf.de:kosit:xrechnung_3.0</cbc:CustomizationID>\n",
            "",
        );
        let report = validate_invoice_xml(&plain_ubl, EinvoiceValidateFormat::Auto, "plain.xml");
        assert!(report.valid(), "{:?}", report.errors);
        assert_eq!(report.format, "ubl");

        let xrechnung = ubl_xrechnung_xml();
        let report =
            validate_invoice_xml(&xrechnung, EinvoiceValidateFormat::Xrechnung, "invoice.xml");
        assert!(report.valid(), "{:?}", report.errors);
        assert_eq!(report.format, "xrechnung");

        let report = validate_invoice_xml(&xrechnung, EinvoiceValidateFormat::Ubl, "invoice.xml");
        assert!(report.valid(), "{:?}", report.errors);
        assert_eq!(report.format, "ubl");
        assert!(
            report.warnings.iter().any(|warning| warning
                .contains("requested format 'ubl' but the document appears to be 'xrechnung'")),
            "{:?}",
            report.warnings
        );

        let report =
            validate_invoice_xml(&xrechnung, EinvoiceValidateFormat::Peppol, "invoice.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "format_profile", Some("profile")),
            "{:?}",
            report.errors
        );
        assert!(report
            .errors
            .iter()
            .any(|error| error.message.contains("Peppol BIS Billing 3.0")));

        let report =
            validate_invoice_xml(&xrechnung, EinvoiceValidateFormat::FacturX, "invoice.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "format_mismatch", Some("root")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn validate_cii_format_mismatch_and_profile_checks() {
        let cii = cii_facturx_xml();
        let report = validate_invoice_xml(&cii, EinvoiceValidateFormat::FacturX, "cii.xml");
        assert!(report.valid(), "{:?}", report.errors);

        let report = validate_invoice_xml(&cii, EinvoiceValidateFormat::Ubl, "cii.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "format_mismatch", Some("root")),
            "{:?}",
            report.errors
        );

        let report = validate_invoice_xml(&cii, EinvoiceValidateFormat::Xrechnung, "cii.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "format_profile", Some("profile")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn validate_detects_line_sum_and_totals_mismatches() {
        let totals = ubl_xrechnung_xml().replace(
            "<cbc:TaxInclusiveAmount currencyID=\"EUR\">119.00</cbc:TaxInclusiveAmount>",
            "<cbc:TaxInclusiveAmount currencyID=\"EUR\">120.00</cbc:TaxInclusiveAmount>",
        );
        let report = validate_invoice_xml(&totals, EinvoiceValidateFormat::Auto, "totals.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "totals_mismatch", Some("total")),
            "{:?}",
            report.errors
        );
        assert!(!has_error(&report, "line_sum_mismatch", Some("subtotal")));

        let line_sum = ubl_xrechnung_xml().replace(
            "<cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID=\"EUR\">100.00</cbc:LineExtensionAmount>",
            "<cac:LegalMonetaryTotal><cbc:LineExtensionAmount currencyID=\"EUR\">90.00</cbc:LineExtensionAmount>",
        );
        let report = validate_invoice_xml(&line_sum, EinvoiceValidateFormat::Auto, "lines.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "line_sum_mismatch", Some("subtotal")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn validate_reports_missing_fields_and_invalid_dates_currencies() {
        let xml = ubl_xrechnung_xml()
            .replace("<cbc:ID>INV-2024-001</cbc:ID>", "")
            .replace(
                "<cbc:IssueDate>2024-05-01</cbc:IssueDate>",
                "<cbc:IssueDate>2024-13-40</cbc:IssueDate>",
            )
            .replace(
                "<cbc:DocumentCurrencyCode>EUR</cbc:DocumentCurrencyCode>",
                "<cbc:DocumentCurrencyCode>eur</cbc:DocumentCurrencyCode>",
            )
            .replace("<cbc:Name>Buyer AG</cbc:Name>", "");
        let report = validate_invoice_xml(&xml, EinvoiceValidateFormat::Xrechnung, "bad.xml");
        assert!(!report.valid());
        for (code, path) in [
            ("missing_field", "invoice_number"),
            ("invalid_date", "invoice_date"),
            ("invalid_currency", "currency"),
            ("missing_field", "buyer.name"),
        ] {
            assert!(
                has_error(&report, code, Some(path)),
                "missing {code} at {path}: {:?}",
                report.errors
            );
        }
    }

    #[test]
    fn validate_checks_iban_mod97_and_non_negative_amounts() {
        let bad_iban =
            ubl_xrechnung_xml().replace("DE89370400440532013000", "DE00370400440532013000");
        let report = validate_invoice_xml(&bad_iban, EinvoiceValidateFormat::Auto, "iban.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "invalid_iban", Some("iban")),
            "{:?}",
            report.errors
        );

        let negative = ubl_xrechnung_xml().replace(
            "<cbc:TaxAmount currencyID=\"EUR\">19.00</cbc:TaxAmount>",
            "<cbc:TaxAmount currencyID=\"EUR\">-19.00</cbc:TaxAmount>",
        );
        let report = validate_invoice_xml(&negative, EinvoiceValidateFormat::Auto, "tax.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "negative_amount", Some("tax")),
            "{:?}",
            report.errors
        );
        assert!(has_error(&report, "totals_mismatch", Some("total")));
    }

    #[test]
    fn validate_reports_no_lines_and_missing_line_fields() {
        let no_lines = ubl_xrechnung_xml().replace(
            "  <cac:InvoiceLine>\n    <cbc:ID>1</cbc:ID>\n    <cbc:InvoicedQuantity unitCode=\"C62\">2</cbc:InvoicedQuantity>\n    <cbc:LineExtensionAmount currencyID=\"EUR\">100.00</cbc:LineExtensionAmount>\n    <cac:Item><cbc:Name>Widget</cbc:Name></cac:Item>\n    <cac:Price><cbc:PriceAmount currencyID=\"EUR\">50.00</cbc:PriceAmount></cac:Price>\n  </cac:InvoiceLine>\n",
            "",
        );
        let report = validate_invoice_xml(&no_lines, EinvoiceValidateFormat::Auto, "lines.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "no_lines", Some("lines")),
            "{:?}",
            report.errors
        );

        let missing_line = ubl_xrechnung_xml().replace(
            "<cac:Item><cbc:Name>Widget</cbc:Name></cac:Item>",
            "<cac:Item></cac:Item>",
        );
        let report = validate_invoice_xml(&missing_line, EinvoiceValidateFormat::Auto, "line.xml");
        assert!(!report.valid());
        assert!(
            has_error(&report, "missing_field", Some("lines[0].description")),
            "{:?}",
            report.errors
        );
    }

    #[test]
    fn validate_rejects_malformed_xml_and_unsupported_roots() {
        let report = validate_invoice_xml(
            "<Invoice><ID>1</Invoice>",
            EinvoiceValidateFormat::Auto,
            "broken.xml",
        );
        assert!(!report.valid());
        assert!(
            has_error(&report, "xml_malformed", None),
            "{:?}",
            report.errors
        );
        assert!(report.errors[0].message.starts_with("malformed XML:"));
        assert_eq!(report.fields, json!({}));

        let report = validate_invoice_xml(
            "<Order xmlns=\"urn:example:order\"/>",
            EinvoiceValidateFormat::Auto,
            "order.xml",
        );
        assert!(!report.valid());
        assert!(
            has_error(&report, "unsupported_root", Some("root")),
            "{:?}",
            report.errors
        );

        let report = validate_invoice_xml(
            "<Invoice xmlns=\"urn:example:wrong\"/>",
            EinvoiceValidateFormat::Auto,
            "wrong.xml",
        );
        assert!(!report.valid());
        assert!(
            has_error(&report, "unsupported_root", Some("root")),
            "{:?}",
            report.errors
        );

        let report = validate_invoice_xml(
            "<Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\"/>",
            EinvoiceValidateFormat::Xrechnung,
            "empty.xml",
        );
        assert!(!report.valid());
        assert!(has_error(&report, "format_profile", Some("profile")));
        assert!(has_error(&report, "missing_field", Some("invoice_number")));
    }

    #[test]
    fn validate_pdf_requires_extracted_xml() {
        let dir = tmpdir("einvoice-pdf");
        let path = dir.join("invoice.pdf");
        fs::write(&path, b"%PDF-1.7\nfake pdf payload").unwrap();
        let report = validate_file(&path, EinvoiceValidateFormat::Auto).unwrap();
        assert!(!report.valid());
        assert_eq!(report.format, "pdf");
        assert!(
            has_error(&report, "pdf_unsupported", None),
            "{:?}",
            report.errors
        );
        assert!(
            report.errors[0].message.contains(
                "Factur-X PDF embedded XML is not supported; extract the XML from the PDF first"
            ),
            "{}",
            report.errors[0].message
        );
        assert_eq!(report.fields, json!({}));
        assert_eq!(report.warnings, vec![STRUCTURAL_DISCLAIMER.to_string()]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn validate_command_returns_error_after_reporting_invalid_document() {
        let dir = tmpdir("einvoice-validate-command");
        let valid_path = dir.join("valid.xml");
        let invalid_path = dir.join("invalid.xml");
        fs::write(&valid_path, ubl_xrechnung_xml()).unwrap();
        fs::write(
            &invalid_path,
            ubl_xrechnung_xml().replace(
                "<cbc:TaxInclusiveAmount currencyID=\"EUR\">119.00</cbc:TaxInclusiveAmount>",
                "<cbc:TaxInclusiveAmount currencyID=\"EUR\">120.00</cbc:TaxInclusiveAmount>",
            ),
        )
        .unwrap();

        let valid_args = EinvoiceValidateArgs {
            file: valid_path,
            format: EinvoiceValidateFormat::Auto,
        };
        run_validate_command(&valid_args, &test_ctx()).unwrap();

        let invalid_args = EinvoiceValidateArgs {
            file: invalid_path,
            format: EinvoiceValidateFormat::Auto,
        };
        let err = run_validate_command(&invalid_args, &test_ctx())
            .expect_err("invalid e-invoice must return an error");
        assert!(
            err.to_string()
                .contains("e-invoice validation failed: 1 error(s)"),
            "unexpected error: {err:#}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------
    // export
    // ------------------------------------------------------------------

    #[test]
    fn export_ubl_xrechnung_from_raw_fields() {
        let generated =
            generate_invoice_export(&invoice_json(), EinvoiceExportFormat::XrechnungUbl, false)
                .unwrap();
        assert_eq!(generated.format, EinvoiceExportFormat::XrechnungUbl);
        assert_eq!(generated.invoice_number, "INV-2024-001");
        let xml = &generated.xml;
        assert!(xml.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n"));
        for needle in [
            "<Invoice xmlns=\"urn:oasis:names:specification:ubl:schema:xsd:Invoice-2\"",
            "xmlns:cac=\"urn:oasis:names:specification:ubl:schema:xsd:CommonAggregateComponents-2\"",
            "xmlns:cbc=\"urn:oasis:names:specification:ubl:schema:xsd:CommonBasicComponents-2\"",
            "<cbc:CustomizationID>urn:cen.eu:en16931:2017#compliant#urn:xeinkauf.de:kosit:xrechnung_3.0</cbc:CustomizationID>",
            "<cbc:ID>INV-2024-001</cbc:ID>",
            "<cbc:IssueDate>2024-05-01</cbc:IssueDate>",
            "<cbc:DueDate>2024-05-31</cbc:DueDate>",
            "<cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>",
            "<cbc:DocumentCurrencyCode>EUR</cbc:DocumentCurrencyCode>",
            "<cbc:Name>Seller GmbH</cbc:Name>",
            "<cbc:Name>Buyer AG</cbc:Name>",
            "<cbc:CompanyID>DE123456789</cbc:CompanyID>",
            "<cbc:StreetName>Hauptstr. 1</cbc:StreetName>",
            "<cbc:TaxAmount currencyID=\"EUR\">19.00</cbc:TaxAmount>",
            "<cbc:LineExtensionAmount currencyID=\"EUR\">100.00</cbc:LineExtensionAmount>",
            "<cbc:TaxInclusiveAmount currencyID=\"EUR\">119.00</cbc:TaxInclusiveAmount>",
            "<cbc:PayableAmount currencyID=\"EUR\">119.00</cbc:PayableAmount>",
            "<cac:InvoiceLine>",
            "<cbc:InvoicedQuantity unitCode=\"C62\">2</cbc:InvoicedQuantity>",
            "<cbc:Name>Widget</cbc:Name>",
            "<cbc:PriceAmount currencyID=\"EUR\">50.00</cbc:PriceAmount>",
            "<cbc:PaymentID>REF-1</cbc:PaymentID>",
            "<cbc:ID>DE89370400440532013000</cbc:ID>",
        ] {
            assert!(xml.contains(needle), "generated XML missing {needle}");
        }
        assert!(!xml.contains("generated XML check reported"));
        assert!(
            !generated
                .warnings
                .iter()
                .any(|warning| warning.contains("generated XML check reported")),
            "{:?}",
            generated.warnings
        );
        assert!(generated.warnings.contains(&EXPORT_DISCLAIMER.to_string()));

        let check = validate_invoice_xml(xml, EinvoiceValidateFormat::Xrechnung, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);
        assert_eq!(check.fields["invoice_number"], json!("INV-2024-001"));
        assert_eq!(check.fields["seller"]["name"], json!("Seller GmbH"));
        assert_eq!(check.fields["subtotal"], json!(100.0));
        assert_eq!(check.fields["tax"], json!(19.0));
        assert_eq!(check.fields["total"], json!(119.0));
        assert_eq!(check.fields["iban"], json!("DE89370400440532013000"));

        let report = export_report_json(&generated, Path::new("out.xml"), true);
        assert_eq!(report["format"], json!("xrechnung-ubl"));
        assert_eq!(report["output"], json!("out.xml"));
        assert_eq!(report["invoice_number"], json!("INV-2024-001"));
        assert_eq!(report["bytes"], json!(xml.len()));
        assert_eq!(report["applied"], json!(true));
    }

    #[test]
    fn export_peppol_and_plain_ubl_customization_ids() {
        let peppol =
            generate_invoice_export(&invoice_json(), EinvoiceExportFormat::PeppolBis, false)
                .unwrap();
        assert!(peppol.xml.contains(
            "<cbc:CustomizationID>urn:cen.eu:en16931:2017#compliant#urn:fdc:peppol.eu:2017:poacc:billing:3.0</cbc:CustomizationID>"
        ));
        assert!(peppol.xml.contains(
            "<cbc:ProfileID>urn:fdc:peppol.eu:2017:poacc:billing:01:1.0</cbc:ProfileID>"
        ));
        let check =
            validate_invoice_xml(&peppol.xml, EinvoiceValidateFormat::Peppol, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);

        let ubl =
            generate_invoice_export(&invoice_json(), EinvoiceExportFormat::Ubl, false).unwrap();
        assert!(!ubl.xml.contains("CustomizationID"));
        assert!(!ubl.xml.contains("ProfileID"));
        assert!(ubl
            .xml
            .contains("<cbc:InvoiceTypeCode>380</cbc:InvoiceTypeCode>"));
        let check = validate_invoice_xml(&ubl.xml, EinvoiceValidateFormat::Ubl, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);
        let auto = validate_invoice_xml(&ubl.xml, EinvoiceValidateFormat::Auto, "generated.xml");
        assert_eq!(auto.format, "ubl");
        assert!(auto.valid(), "{:?}", auto.errors);
    }

    #[test]
    fn export_cii_and_facturx_xml() {
        let facturx =
            generate_invoice_export(&invoice_json(), EinvoiceExportFormat::FacturX, false).unwrap();
        for needle in [
            "<rsm:CrossIndustryInvoice xmlns:rsm=\"urn:un:unece:uncefact:data:standard:CrossIndustryInvoice:100\"",
            "xmlns:ram=\"urn:un:unece:uncefact:data:standard:ReusableAggregateBusinessInformationEntity:100\"",
            "xmlns:udt=\"urn:un:unece:uncefact:data:standard:UnqualifiedDataType:100\"",
            "<rsm:ExchangedDocumentContext>",
            "<ram:ID>urn:cen.eu:en16931:2017#compliant#urn:factur-x.eu:1p0:basic</ram:ID>",
            "<ram:ID>INV-2024-001</ram:ID>",
            "<ram:TypeCode>380</ram:TypeCode>",
            "<udt:DateTimeString format=\"102\">20240501</udt:DateTimeString>",
            "<ram:Name>Seller GmbH</ram:Name>",
            "<ram:Name>Buyer AG</ram:Name>",
            "<ram:ChargeAmount>50.00</ram:ChargeAmount>",
            "<ram:BilledQuantity unitCode=\"C62\">2</ram:BilledQuantity>",
            "<ram:LineTotalAmount>100.00</ram:LineTotalAmount>",
            "<ram:InvoiceCurrencyCode>EUR</ram:InvoiceCurrencyCode>",
            "<ram:TaxTotalAmount currencyID=\"EUR\">19.00</ram:TaxTotalAmount>",
            "<ram:GrandTotalAmount>119.00</ram:GrandTotalAmount>",
            "<ram:DuePayableAmount>119.00</ram:DuePayableAmount>",
            "<ram:IBANID>DE89370400440532013000</ram:IBANID>",
        ] {
            assert!(facturx.xml.contains(needle), "Factur-X CII XML missing {needle}");
        }
        assert!(
            facturx
                .warnings
                .iter()
                .any(|warning| warning.contains("Factur-X export is CII XML only; no PDF/A-3")),
            "{:?}",
            facturx.warnings
        );
        let check = validate_invoice_xml(
            &facturx.xml,
            EinvoiceValidateFormat::FacturX,
            "generated.xml",
        );
        assert!(check.valid(), "{:?}", check.errors);
        assert_eq!(check.fields["invoice_number"], json!("INV-2024-001"));
        assert_eq!(check.fields["invoice_date"], json!("2024-05-01"));
        assert_eq!(check.fields["due_date"], json!("2024-05-31"));
        assert_eq!(check.fields["seller"]["name"], json!("Seller GmbH"));
        assert_eq!(check.fields["total"], json!(119.0));

        let cii =
            generate_invoice_export(&invoice_json(), EinvoiceExportFormat::Cii, false).unwrap();
        assert!(!cii.xml.contains("ExchangedDocumentContext"));
        assert!(!cii
            .xml
            .contains("GuidelineSpecifiedDocumentContextParameter"));
        let check = validate_invoice_xml(&cii.xml, EinvoiceValidateFormat::Cii, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);
        let auto = validate_invoice_xml(&cii.xml, EinvoiceValidateFormat::Auto, "generated.xml");
        assert_eq!(auto.format, "cii");
        assert!(auto.valid(), "{:?}", auto.errors);
    }

    #[test]
    fn export_escapes_xml_text_and_attributes() {
        let mut invoice = invoice_json();
        invoice["seller"]["name"] = json!("Seller & <Co> \"GmbH\"");
        invoice["buyer"]["name"] = json!("Buyer's AG");
        invoice["lines"][0]["description"] = json!("Widget <A> & 'B'");
        let generated =
            generate_invoice_export(&invoice, EinvoiceExportFormat::Ubl, false).unwrap();
        assert!(generated
            .xml
            .contains("Seller &amp; &lt;Co&gt; &quot;GmbH&quot;"));
        assert!(generated.xml.contains("Buyer&apos;s AG"));
        assert!(generated
            .xml
            .contains("Widget &lt;A&gt; &amp; &apos;B&apos;"));
        assert!(!generated.xml.contains("Seller & <Co>"));

        let check =
            validate_invoice_xml(&generated.xml, EinvoiceValidateFormat::Ubl, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);
        assert_eq!(
            check.fields["seller"]["name"],
            json!("Seller & <Co> \"GmbH\"")
        );
        assert_eq!(check.fields["buyer"]["name"], json!("Buyer's AG"));
        assert_eq!(
            check.fields["lines"][0]["description"],
            json!("Widget <A> & 'B'")
        );
    }

    #[test]
    fn export_accepts_ai_extract_wrapper_and_gates_needs_review() {
        let wrapped = json!({
            "data": invoice_json(),
            "needs_review": true,
            "source": "invoice.pdf"
        });
        let err = generate_invoice_export(&wrapped, EinvoiceExportFormat::Ubl, false)
            .expect_err("needs_review must be refused without force");
        assert_eq!(
            err.to_string(),
            "refusing to export a result marked needs_review without --force"
        );

        let generated = generate_invoice_export(&wrapped, EinvoiceExportFormat::Ubl, true).unwrap();
        assert!(generated.warnings.iter().any(|warning| {
            warning
                .contains("result is marked needs_review; exporting because --force was supplied")
        }));
        assert!(generated.xml.contains("<cbc:ID>INV-2024-001</cbc:ID>"));

        let review_false = json!({"data": invoice_json(), "needs_review": false});
        assert!(generate_invoice_export(&review_false, EinvoiceExportFormat::Ubl, false).is_ok());

        let err = generate_invoice_export(&json!({"data": []}), EinvoiceExportFormat::Ubl, false)
            .expect_err("data must be an object");
        assert_eq!(
            err.to_string(),
            "result 'data' must be an object of invoice fields"
        );

        let err = generate_invoice_export(
            &json!({"data": invoice_json(), "needs_review": "yes"}),
            EinvoiceExportFormat::Ubl,
            false,
        )
        .expect_err("needs_review must be boolean");
        assert_eq!(err.to_string(), "'needs_review' must be a boolean");

        let err = generate_invoice_export(&json!([]), EinvoiceExportFormat::Ubl, false)
            .expect_err("root must be an object");
        assert_eq!(
            err.to_string(),
            "result JSON must be an object (an ai_extract item or a raw invoice fields object)"
        );
    }

    #[test]
    fn export_reports_missing_required_fields() {
        let err = generate_invoice_export(&json!({}), EinvoiceExportFormat::Ubl, false)
            .expect_err("missing fields must fail");
        let message = format!("{err:#}");
        assert!(
            message.starts_with("result is missing required invoice field(s): "),
            "{message}"
        );
        for needle in [
            "invoice_number",
            "invoice_date",
            "currency",
            "seller.name",
            "buyer.name",
            "subtotal",
            "tax",
            "total",
            "lines",
        ] {
            assert!(message.contains(needle), "missing {needle} in {message}");
        }

        let mut bad_date = invoice_json();
        bad_date["invoice_date"] = json!("01/05/2024");
        let err = generate_invoice_export(&bad_date, EinvoiceExportFormat::Ubl, false)
            .expect_err("invalid date must fail");
        assert_eq!(
            err.to_string(),
            "invoice_date '01/05/2024' is not an ISO date (YYYY-MM-DD)"
        );

        let mut bad_currency = invoice_json();
        bad_currency["currency"] = json!("EURO");
        let err = generate_invoice_export(&bad_currency, EinvoiceExportFormat::Ubl, false)
            .expect_err("invalid currency must fail");
        assert_eq!(
            err.to_string(),
            "currency 'EURO' is not a three-letter uppercase ISO 4217 code"
        );

        let mut negative_rate = invoice_json();
        negative_rate["tax_rate"] = json!(-1.0);
        let err = generate_invoice_export(&negative_rate, EinvoiceExportFormat::Ubl, false)
            .expect_err("negative tax rate must fail");
        assert_eq!(err.to_string(), "tax_rate must be a non-negative number");

        let mut bad_category = invoice_json();
        bad_category["tax_category"] = json!("standard");
        let err = generate_invoice_export(&bad_category, EinvoiceExportFormat::Ubl, false)
            .expect_err("invalid category must fail");
        assert_eq!(
            err.to_string(),
            "tax_category 'STANDARD' must be a single uppercase letter category code (e.g. S, Z, E)"
        );
    }

    #[test]
    fn export_computes_lines_and_derives_tax_fields() {
        let mut minimal = invoice_json();
        let object = minimal.as_object_mut().unwrap();
        object.remove("tax_rate");
        object.remove("tax_category");
        object.remove("payment_reference");
        if let Some(line) = minimal["lines"][0].as_object_mut() {
            line.remove("amount");
            line.remove("unit_code");
        }

        let generated =
            generate_invoice_export(&minimal, EinvoiceExportFormat::Ubl, false).unwrap();
        assert!(generated
            .warnings
            .iter()
            .any(|warning| warning.contains("line 1 has no unit code; using 'C62'")));
        assert!(generated.warnings.iter().any(
            |warning| warning.contains("tax_rate not provided; deriving an effective VAT rate")
        ));
        assert!(generated.warnings.iter().any(
            |warning| warning.contains("tax_category not provided; using 'S' (standard rate)")
        ));
        assert!(generated.xml.contains("<cbc:Percent>19.00</cbc:Percent>"));
        assert!(generated
            .xml
            .contains("<cbc:InvoicedQuantity unitCode=\"C62\">2</cbc:InvoicedQuantity>"));
        assert!(generated.xml.contains(
            "<cbc:LineExtensionAmount currencyID=\"EUR\">100.00</cbc:LineExtensionAmount>"
        ));

        let check =
            validate_invoice_xml(&generated.xml, EinvoiceValidateFormat::Ubl, "generated.xml");
        assert!(check.valid(), "{:?}", check.errors);
        assert_eq!(check.fields["lines"][0]["amount"], json!(100.0));
        assert_eq!(check.fields["lines"][0]["unit_code"], json!("C62"));
    }

    #[test]
    fn export_command_previews_requires_apply_and_overwrite() {
        let dir = tmpdir("einvoice-export-command");
        let result_path = dir.join("result.json");
        let output_path = dir.join("invoice.xml");
        fs::write(
            &result_path,
            serde_json::to_string_pretty(&invoice_json()).unwrap(),
        )
        .unwrap();

        let mut args = EinvoiceExportArgs {
            result: result_path.clone(),
            format: EinvoiceExportFormat::XrechnungUbl,
            output: output_path.clone(),
            force: false,
            apply: false,
            overwrite: false,
        };

        run_export_command(&args, &test_ctx()).unwrap();
        assert!(
            !output_path.exists(),
            "preview must not write the output file"
        );

        args.apply = true;
        run_export_command(&args, &test_ctx()).unwrap();
        let written = fs::read_to_string(&output_path).unwrap();
        assert!(written.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(written.contains("<cbc:ID>INV-2024-001</cbc:ID>"));

        let err = run_export_command(&args, &test_ctx())
            .expect_err("existing output must require --overwrite");
        assert!(
            format!("{err:#}").contains("already exists (use --overwrite to replace it)"),
            "unexpected error: {err:#}"
        );

        let mut changed = invoice_json();
        changed["invoice_number"] = json!("INV-2024-002");
        fs::write(
            &result_path,
            serde_json::to_string_pretty(&changed).unwrap(),
        )
        .unwrap();
        args.overwrite = true;
        run_export_command(&args, &test_ctx()).unwrap();
        let replaced = fs::read_to_string(&output_path).unwrap();
        assert!(replaced.contains("<cbc:ID>INV-2024-002</cbc:ID>"));
        assert!(!replaced.contains("<cbc:ID>INV-2024-001</cbc:ID>"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_command_rejects_needs_review_without_force() {
        let dir = tmpdir("einvoice-export-review");
        let result_path = dir.join("result.json");
        let output_path = dir.join("invoice.xml");
        fs::write(
            &result_path,
            serde_json::to_string(&json!({
                "data": invoice_json(),
                "needs_review": true
            }))
            .unwrap(),
        )
        .unwrap();
        let mut args = EinvoiceExportArgs {
            result: result_path,
            format: EinvoiceExportFormat::Cii,
            output: output_path.clone(),
            force: false,
            apply: true,
            overwrite: false,
        };
        let err = run_export_command(&args, &test_ctx())
            .expect_err("needs_review must be refused without --force");
        assert!(err
            .to_string()
            .contains("refusing to export a result marked needs_review without --force"));
        assert!(!output_path.exists());

        args.force = true;
        run_export_command(&args, &test_ctx()).unwrap();
        assert!(output_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
