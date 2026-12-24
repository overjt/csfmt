/// Every trivia, token, and composite node kind in the C# CST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxKind {
    // --- Trivia ---
    Whitespace,
    EndOfLine,
    SingleLineComment,
    MultiLineComment,
    XmlDocComment,
    PreprocessorDirective,
    /// Source lines inside an inactive `#if`/`#elif`/`#else` branch (only produced when
    /// parsing with a known set of preprocessor symbols, like Roslyn's disabled text).
    DisabledText,

    // --- Tokens: Literals & Identifiers ---
    Identifier,
    NumericLiteral,
    StringLiteral,
    CharLiteral,

    // --- Tokens: Keywords ---
    /// Reserved C# keyword (`class`, `if`, `return`, `int`, ...).
    Keyword,
    /// Contextual C# keyword (`var`, `async`, `await`, `record`, `get`, `set`, ...).
    ContextualKeyword,

    // --- Tokens: Punctuation & Operators ---
    OpenBrace,
    CloseBrace,
    OpenParen,
    CloseParen,
    OpenBracket,
    CloseBracket,
    Semicolon,
    Comma,
    Dot,
    Colon,
    Operator,
    Unknown,
    Eof,

    // --- Composite Nodes: Compilation Unit, Namespaces & Attributes ---
    CompilationUnit,
    UsingDirective,
    ExternAliasDirective,
    NamespaceDeclaration,
    FileScopedNamespaceDeclaration,
    AttributeList,
    Attribute,

    // --- Composite Nodes: Type Declarations & Clauses ---
    ClassDeclaration,
    StructDeclaration,
    RecordDeclaration,
    /// C# 15 `union U(A, B);`.
    UnionDeclaration,
    InterfaceDeclaration,
    EnumDeclaration,
    DelegateDeclaration,
    BaseList,
    TypeParameterList,
    TypeParameterConstraintClause,

    // --- Composite Nodes: Member Declarations & Signatures ---
    FieldDeclaration,
    PropertyDeclaration,
    AccessorList,
    AccessorDeclaration,
    MethodDeclaration,
    ConstructorDeclaration,
    ConstructorInitializer,
    DestructorDeclaration,
    IndexerDeclaration,
    EventDeclaration,
    OperatorDeclaration,
    ExtensionDeclaration,
    EnumMemberDeclaration,
    ParameterList,
    Parameter,
    ArrowExpressionClause,

    // --- Composite Nodes: Statements ---
    Block,
    IfStatement,
    ElseClause,
    SwitchStatement,
    SwitchSection,
    SwitchLabel,
    ForStatement,
    ForEachStatement,
    WhileStatement,
    DoStatement,
    TryStatement,
    CatchClause,
    FinallyClause,
    UsingStatement,
    LockStatement,
    FixedStatement,
    CheckedStatement,
    UnsafeStatement,
    LocalDeclarationStatement,
    ExpressionStatement,
    ReturnStatement,
    ThrowStatement,
    YieldStatement,
    BreakStatement,
    ContinueStatement,
    GotoStatement,
    LabeledStatement,
    EmptyStatement,
    LocalFunctionStatement,

    // --- Composite Nodes: Expressions ---
    InvocationExpression,
    MemberAccessExpression,
    ElementAccessExpression,
    ObjectCreationExpression,
    InitializerExpression,
    AnonymousObjectCreationExpression,
    ArrayCreationExpression,
    CollectionExpression,
    CastExpression,
    BinaryExpression,
    PrefixUnaryExpression,
    PostfixUnaryExpression,
    AssignmentExpression,
    ConditionalExpression,
    LambdaExpression,
    SwitchExpression,
    SwitchExpressionArm,
    QueryExpression,
    QueryClause,
    ParenthesizedExpression,
    TypeOfExpression,
    NameOfExpression,
    DefaultExpression,
    AwaitExpression,
    ThrowExpression,
    WithExpression,
    TupleExpression,

    // --- Composite Nodes: Arguments, Names & Types ---
    ArgumentList,
    Argument,
    BracketedArgumentList,
    BracketedParameterList,
    TypeArgumentList,
    QualifiedName,
    GenericName,
    ArrayType,
    NullableType,
    TupleType,

    // --- Composite Nodes: Fallback / Recovery ---
    TokenTree,
    /// A member that is only a type (and modifiers), like Roslyn's `IncompleteMemberSyntax`.
    IncompleteMember,
    Error,
}

impl SyntaxKind {
    /// Returns `true` if this kind represents trivia (whitespace, EOL, comments, directives).
    pub const fn is_trivia(self) -> bool {
        matches!(
            self,
            Self::Whitespace
                | Self::EndOfLine
                | Self::SingleLineComment
                | Self::MultiLineComment
                | Self::XmlDocComment
                | Self::PreprocessorDirective
                | Self::DisabledText
        )
    }

    /// Returns `true` if this kind represents a leaf token (including `Eof`).
    pub const fn is_token(self) -> bool {
        matches!(
            self,
            Self::Identifier
                | Self::NumericLiteral
                | Self::StringLiteral
                | Self::CharLiteral
                | Self::Keyword
                | Self::ContextualKeyword
                | Self::OpenBrace
                | Self::CloseBrace
                | Self::OpenParen
                | Self::CloseParen
                | Self::OpenBracket
                | Self::CloseBracket
                | Self::Semicolon
                | Self::Comma
                | Self::Dot
                | Self::Colon
                | Self::Operator
                | Self::Unknown
                | Self::Eof
        )
    }

    /// Returns `true` if this kind represents a composite CST node.
    pub const fn is_node(self) -> bool {
        !self.is_trivia() && !self.is_token()
    }

    /// Returns `true` if this kind is a reserved or contextual keyword token.
    pub const fn is_keyword(self) -> bool {
        matches!(self, Self::Keyword | Self::ContextualKeyword)
    }

    /// Returns `true` if this kind is a type declaration node.
    pub const fn is_type_declaration(self) -> bool {
        matches!(
            self,
            Self::ClassDeclaration
                | Self::StructDeclaration
                | Self::UnionDeclaration
                | Self::RecordDeclaration
                | Self::InterfaceDeclaration
                | Self::EnumDeclaration
                | Self::DelegateDeclaration
        )
    }

    /// Returns `true` if this kind is a type member declaration node.
    pub const fn is_member_declaration(self) -> bool {
        self.is_type_declaration()
            || matches!(
                self,
                Self::FieldDeclaration
                    | Self::PropertyDeclaration
                    | Self::MethodDeclaration
                    | Self::ConstructorDeclaration
                    | Self::DestructorDeclaration
                    | Self::IndexerDeclaration
                    | Self::EventDeclaration
                    | Self::OperatorDeclaration
                    | Self::ExtensionDeclaration
                    | Self::EnumMemberDeclaration
            )
    }

    /// Returns `true` if this kind is a statement node.
    pub const fn is_statement(self) -> bool {
        matches!(
            self,
            Self::Block
                | Self::IfStatement
                | Self::SwitchStatement
                | Self::ForStatement
                | Self::ForEachStatement
                | Self::WhileStatement
                | Self::DoStatement
                | Self::TryStatement
                | Self::UsingStatement
                | Self::LockStatement
                | Self::FixedStatement
                | Self::CheckedStatement
                | Self::UnsafeStatement
                | Self::LocalDeclarationStatement
                | Self::ExpressionStatement
                | Self::ReturnStatement
                | Self::ThrowStatement
                | Self::YieldStatement
                | Self::BreakStatement
                | Self::ContinueStatement
                | Self::GotoStatement
                | Self::LabeledStatement
                | Self::EmptyStatement
                | Self::LocalFunctionStatement
        )
    }

    /// Returns `true` if this kind is an expression node.
    pub const fn is_expression(self) -> bool {
        matches!(
            self,
            Self::InvocationExpression
                | Self::MemberAccessExpression
                | Self::ElementAccessExpression
                | Self::ObjectCreationExpression
                | Self::InitializerExpression
                | Self::AnonymousObjectCreationExpression
                | Self::ArrayCreationExpression
                | Self::CollectionExpression
                | Self::CastExpression
                | Self::BinaryExpression
                | Self::PrefixUnaryExpression
                | Self::PostfixUnaryExpression
                | Self::AssignmentExpression
                | Self::ConditionalExpression
                | Self::LambdaExpression
                | Self::SwitchExpression
                | Self::QueryExpression
                | Self::ParenthesizedExpression
                | Self::TypeOfExpression
                | Self::NameOfExpression
                | Self::DefaultExpression
                | Self::AwaitExpression
                | Self::ThrowExpression
                | Self::WithExpression
                | Self::TupleExpression
        )
    }

    /// Returns `true` if `text` is a reserved C# keyword.
    pub fn is_reserved_keyword(text: &str) -> bool {
        matches!(
            text,
            "abstract"
                | "as"
                | "base"
                | "bool"
                | "break"
                | "byte"
                | "case"
                | "catch"
                | "char"
                | "checked"
                | "class"
                | "const"
                | "continue"
                | "decimal"
                | "default"
                | "delegate"
                | "do"
                | "double"
                | "else"
                | "enum"
                | "event"
                | "explicit"
                | "extern"
                | "false"
                | "finally"
                | "fixed"
                | "float"
                | "for"
                | "foreach"
                | "goto"
                | "if"
                | "implicit"
                | "in"
                | "int"
                | "interface"
                | "internal"
                | "is"
                | "lock"
                | "long"
                | "namespace"
                | "new"
                | "null"
                | "object"
                | "operator"
                | "out"
                | "override"
                | "params"
                | "private"
                | "protected"
                | "public"
                | "readonly"
                | "ref"
                | "return"
                | "sbyte"
                | "sealed"
                | "short"
                | "sizeof"
                | "stackalloc"
                | "static"
                | "string"
                | "struct"
                | "switch"
                | "this"
                | "throw"
                | "true"
                | "try"
                | "typeof"
                | "uint"
                | "ulong"
                | "unchecked"
                | "unsafe"
                | "ushort"
                | "using"
                | "virtual"
                | "void"
                | "volatile"
                | "while"
        )
    }

    /// Returns `true` if `text` is a contextual C# keyword.
    pub fn is_contextual_keyword(text: &str) -> bool {
        matches!(
            text,
            "add"
                | "alias"
                | "allows"
                | "and"
                | "ascending"
                | "async"
                | "await"
                | "by"
                | "descending"
                | "dynamic"
                | "equals"
                | "extension"
                | "field"
                | "file"
                | "from"
                | "get"
                | "global"
                | "group"
                | "init"
                | "into"
                | "join"
                | "let"
                | "managed"
                | "nameof"
                | "nint"
                | "not"
                | "notnull"
                | "nuint"
                | "on"
                | "or"
                | "orderby"
                | "partial"
                | "record"
                | "remove"
                | "required"
                | "scoped"
                | "select"
                | "set"
                | "union"
                | "unmanaged"
                | "value"
                | "var"
                | "when"
                | "where"
                | "with"
                | "yield"
        )
    }

    /// Returns `true` if `text` is a reserved C# keyword (backwards-compatible alias).
    pub fn is_keyword_text(text: &str) -> bool {
        Self::is_reserved_keyword(text)
    }
}
