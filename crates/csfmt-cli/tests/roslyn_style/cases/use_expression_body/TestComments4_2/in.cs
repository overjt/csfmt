class C
{
    void Bar() => Bar();

    void Goo()
    {
        Bar(); // Comment
    }
}