class TypeName
{
    bool MethodName(string value)
    {
        return value is object
               && value is
                 {
                     Length: 2,
                 };
    }
}